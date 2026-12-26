use super::scheduler::{Reply, Scheduler};
use lsp_server::{Message, Notification};
use lsp_types::{
    Diagnostic, DiagnosticRelatedInformation, DiagnosticSeverity, DidChangeTextDocumentParams,
    DidChangeWatchedFilesParams, DidCloseTextDocumentParams, DidOpenTextDocumentParams,
    FileChangeType, Location, NumberOrString, Position, PublishDiagnosticsClientCapabilities,
    PublishDiagnosticsParams, Range, Uri,
};
use std::io;
use zil_ide::{DiskChange, Edit, EditorDiagnostic, Outcome, Position as Point};

pub type SendMessage<'a> = dyn FnMut(Message) -> io::Result<()> + 'a;

fn file_path(uri: &Uri) -> Result<String, String> {
    if !uri.scheme().is_some_and(|s| s.eq_lowercase("file"))
        || uri.query().is_some()
        || uri.fragment().is_some()
    {
        return Err("expected an absolute file URI".into());
    }
    let path = uri
        .path()
        .as_estr()
        .decode()
        .into_string()
        .map_err(|e| e.to_string())?;
    if !path.starts_with('/') || path.contains('\0') {
        return Err("invalid file path".into());
    }
    let host = uri.authority().map_or("", |a| a.as_str());
    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
        #[cfg(windows)]
        return Ok(format!("//{host}{path}").replace('/', "\\"));
        #[cfg(not(windows))]
        return Err("non-local file URI".into());
    }
    #[cfg(windows)]
    {
        let path = path.trim_start_matches('/');
        if !std::path::Path::new(path).is_absolute() {
            return Err("expected an absolute Windows path".into());
        }
        Ok(path.replace('/', "\\"))
    }
    #[cfg(not(windows))]
    Ok(path.into_owned())
}

fn point(p: Position) -> Point {
    Point {
        line: p.line,
        character: p.character,
    }
}

fn range(r: &std::ops::Range<Point>) -> Range {
    Range::new(
        Position::new(r.start.line, r.start.character),
        Position::new(r.end.line, r.end.character),
    )
}

fn diagnostic(d: &EditorDiagnostic, uri: &Uri, related: bool) -> Option<Diagnostic> {
    let span = range(d.range.as_ref().ok()?);
    let raw = &d.raw;
    let mut message = raw.message.clone();
    for note in &raw.notes {
        message.push('\n');
        message.push_str(note);
    }
    let mut locations = Vec::new();
    for (item, r) in raw.related.iter().zip(&d.related) {
        let detail = format!("{}: {}", item.role.as_str(), item.message);
        if related && let Ok(r) = r {
            // A projected range is bound to the current in-memory document.
            locations.push(DiagnosticRelatedInformation {
                location: Location::new(uri.clone(), range(r)),
                message: detail,
            });
        } else {
            message.push('\n');
            message.push_str(&detail);
        }
    }
    Some(Diagnostic {
        range: span,
        severity: Some(if raw.is_warning() {
            DiagnosticSeverity::WARNING
        } else {
            DiagnosticSeverity::ERROR
        }),
        code: Some(NumberOrString::String(raw.code.clone())),
        source: Some("zil".into()),
        message,
        related_information: (!locations.is_empty()).then_some(locations),
        ..Diagnostic::default()
    })
}

pub fn log(send: &mut SendMessage, message: &str) -> io::Result<()> {
    send(
        Notification::new(
            "window/logMessage".into(),
            serde_json::json!({"type": 2, "message": message}),
        )
        .into(),
    )
}

#[derive(Default)]
pub struct Client {
    pub scheduler: Scheduler,
    pub caps: PublishDiagnosticsClientCapabilities,
}

impl Client {
    pub fn configure(&mut self, options: Option<&serde_json::Value>) -> Result<(), String> {
        if let Some(entries) = options.and_then(|v| v.pointer("/zil/entries")) {
            let uris: Vec<Uri> =
                serde_json::from_value(entries.clone()).map_err(|e| e.to_string())?;
            if uris.is_empty() {
                return Err("expected at least one ZIL entry URI".into());
            }
            self.scheduler.entries = Some(uris.iter().map(file_path).collect::<Result<_, _>>()?);
        }
        Ok(())
    }

    fn publish(&mut self, send: &mut SendMessage) -> io::Result<()> {
        let state = &mut self.scheduler;
        let mut result = Ok(());
        state.workspace.publish(|p| {
            let Some(buf) = state.buffers.get(&p.path) else {
                return;
            };
            let version = p
                .version
                .filter(|_| self.caps.version_support == Some(true));
            let related = self.caps.related_information == Some(true);
            let items = p
                .diagnostics
                .iter()
                .filter_map(|d| diagnostic(d, &buf.uri, related))
                .collect();
            let params = PublishDiagnosticsParams::new(buf.uri.clone(), items, version);
            if result.is_ok() {
                result = send(
                    Notification::new("textDocument/publishDiagnostics".into(), params).into(),
                );
            }
        });
        result
    }

    pub fn finish(&mut self, reply: Reply, send: &mut SendMessage) -> io::Result<()> {
        let outcome = self.scheduler.finish(&reply);
        let report = reply.response.report();
        match outcome {
            Outcome::Cancelled | Outcome::Stale => {}
            Outcome::Failed(status) => {
                log(send, &format!("ZIL check incomplete ({status})"))?;
                for d in &report.compiler().diagnostics {
                    eprintln!("{}", d.to_json());
                }
            }
            Outcome::Partial => {
                for d in report.diagnostics().filter(|d| d.range.is_err()) {
                    eprintln!("{}", d.raw.to_json());
                    log(
                        send,
                        &format!(
                            "ZIL {} (no confirmed source range): {}",
                            d.raw.code, d.raw.message
                        ),
                    )?;
                }
            }
            Outcome::Complete => {}
        }
        if !matches!(outcome, Outcome::Cancelled | Outcome::Stale) {
            self.publish(send)?;
        }
        if let Some(mut trace) = reply.trace {
            trace["outcome"] = format!("{outcome:?}").into();
            eprintln!("{trace}");
        }
        Ok(())
    }

    pub fn notify(&mut self, note: Notification, send: &mut SendMessage) -> io::Result<()> {
        let previous_count = self.scheduler.buffers.len();
        let watched = note.method == "workspace/didChangeWatchedFiles";
        match self.edit(note) {
            Err(message) => return log(send, &format!("ZIL ignored edit: {message}")),
            Ok(Some(path)) => {
                // Keep the original URI until the withdrawal has been written.
                self.publish(send)?;
                self.scheduler.closed(&path);
                return Ok(());
            }
            Ok(None) => {}
        }
        // Let the next Parse replace the old list in one publication. A second open
        // document invalidates Verify on the first one without scheduling another Parse there.
        if previous_count == 1
            && self.scheduler.buffers.len() == 2
            && self.scheduler.entries.is_none()
        {
            self.publish(send)?;
            log(
                send,
                "ZIL switched to syntax diagnostics. Unsaved dependencies cannot be verified together yet.",
            )?;
        } else if watched {
            self.publish(send)?;
        }
        Ok(())
    }

    fn edit(&mut self, note: Notification) -> Result<Option<String>, String> {
        let ws = &mut self.scheduler.workspace;
        match note.method.as_str() {
            "workspace/didChangeWatchedFiles" => {
                let p: DidChangeWatchedFilesParams =
                    serde_json::from_value(note.params).map_err(|e| e.to_string())?;
                let changes = p
                    .changes
                    .iter()
                    .map(|event| {
                        let change = match event.typ {
                            FileChangeType::CREATED | FileChangeType::CHANGED => {
                                DiskChange::Present
                            }
                            FileChangeType::DELETED => DiskChange::Deleted,
                            _ => return Err("unknown file change type".to_owned()),
                        };
                        Ok((file_path(&event.uri)?, change))
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                self.scheduler.watched(&changes);
            }
            "textDocument/didOpen" => {
                let p: DidOpenTextDocumentParams =
                    serde_json::from_value(note.params).map_err(|e| e.to_string())?;
                let doc = p.text_document;
                let path = file_path(&doc.uri)?;
                ws.open(&path, doc.version, doc.text)
                    .map_err(|e| format!("{e:?}"))?;
                self.scheduler.edited(path, doc.uri);
            }
            "textDocument/didChange" => {
                let p: DidChangeTextDocumentParams =
                    serde_json::from_value(note.params).map_err(|e| e.to_string())?;
                let doc = p.text_document;
                let path = file_path(&doc.uri)?;
                let edits: Vec<_> = p
                    .content_changes
                    .iter()
                    .map(|c| Edit {
                        range: c.range.map(|r| point(r.start)..point(r.end)),
                        text: &c.text,
                    })
                    .collect();
                ws.change_lsp(&path, doc.version, &edits)
                    .map_err(|e| format!("{e:?}"))?;
                self.scheduler.edited(path, doc.uri);
            }
            "textDocument/didClose" => {
                let p: DidCloseTextDocumentParams =
                    serde_json::from_value(note.params).map_err(|e| e.to_string())?;
                let path = file_path(&p.text_document.uri)?;
                ws.close(&path).map_err(|e| format!("{e:?}"))?;
                return Ok(Some(path));
            }
            _ => {}
        }
        Ok(None)
    }
}
