use super::scheduler::{Reply, Scheduler};
use lsp_server::{Message, Notification};
use lsp_types::{
    Diagnostic, DiagnosticRelatedInformation, DiagnosticSeverity, DidChangeTextDocumentParams,
    DidChangeWatchedFilesParams, DidCloseTextDocumentParams, DidOpenTextDocumentParams,
    FileChangeType, Location, NumberOrString, Position, PublishDiagnosticsClientCapabilities,
    PublishDiagnosticsParams, Range, Uri,
};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
    sync::Arc,
};
use zil_driver::{CompileOptions, ProjectManifest};
use zil_ide::{DiskChange, Edit, EditorDiagnostic, Outcome, Position as Point};

#[path = "navigation.rs"]
pub mod navigation;

pub type SendMessage<'a> = dyn FnMut(Message) -> io::Result<()> + 'a;

fn decoded_path(uri: &Uri) -> Result<String, String> {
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

pub(super) fn file_path(uri: &Uri) -> Result<String, String> {
    let path = decoded_path(uri)?;
    zil_driver::normalize_input_path(std::path::Path::new(&path))
        .into_os_string()
        .into_string()
        .map_err(|_| "non-UTF8 file path".into())
}

pub(super) fn is_proof_sidecar(path: &str) -> bool {
    path.ends_with(".zilp")
}

pub(super) fn saved_path(note: &Notification) -> Result<String, String> {
    let p: lsp_types::DidSaveTextDocumentParams =
        serde_json::from_value(note.params.clone()).map_err(|e| e.to_string())?;
    file_path(&p.text_document.uri)
}

// Keep verbatim prefixes in compiler identities, but not in file URIs or protocol traces.
pub(super) fn client_path(path: &str) -> std::borrow::Cow<'_, str> {
    #[cfg(windows)]
    if let Some(rest) = path.strip_prefix(r"\\?\") {
        if let Some(share) = rest.strip_prefix(r"UNC\") {
            return format!(r"\\{share}").into();
        }
        return rest.into();
    }
    path.into()
}

pub(super) fn disk_uri(path: &str) -> Option<Uri> {
    if !Path::new(path).is_absolute() {
        return None;
    }
    let mut uri = String::from("file://");
    #[cfg(windows)]
    let path = client_path(path).replace('\\', "/");
    #[cfg(windows)]
    let path = path.strip_prefix("//").unwrap_or_else(|| {
        uri.push('/');
        &path
    });
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~:".contains(&b) {
            uri.push(b as char);
        } else {
            use std::fmt::Write;
            write!(uri, "%{b:02X}").ok()?;
        }
    }
    uri.parse().ok()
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

fn details(
    d: &EditorDiagnostic,
    resolve: impl Fn(&str) -> Option<Uri>,
) -> (String, Vec<DiagnosticRelatedInformation>) {
    let raw = &d.raw;
    let mut message = raw.message.clone();
    for note in &raw.notes {
        message.push('\n');
        message.push_str(note);
    }
    let mut locations = Vec::new();
    for ((item, r), path) in raw.related.iter().zip(&d.related).zip(&d.related_paths) {
        let detail = format!("{}: {}", item.role.as_str(), item.message);
        if let Ok(r) = r
            && let Some(uri) = path.as_deref().and_then(&resolve)
        {
            // A projected range is bound to the current in-memory document.
            locations.push(DiagnosticRelatedInformation {
                location: Location::new(uri, range(r)),
                message: detail,
            });
        } else {
            message.push('\n');
            message.push_str(&detail);
            if let Some(path) = path {
                message.push_str(&format!(" ({path}"));
                if let Ok(r) = r {
                    message.push_str(&format!(":{}:{}", r.start.line + 1, r.start.character + 1));
                }
                message.push(')');
            }
        }
    }
    (message, locations)
}

fn diagnostic(
    d: &EditorDiagnostic,
    caps: &PublishDiagnosticsClientCapabilities,
    resolve: impl Fn(&str) -> Option<Uri>,
) -> Option<Diagnostic> {
    let span = range(d.range.as_ref().ok()?);
    let raw = &d.raw;
    let (message, locations) = details(d, |path| {
        if caps.related_information == Some(true) {
            resolve(path)
        } else {
            None
        }
    });
    let data =
        (caps.data_support == Some(true)).then(|| {
            let related: Vec<_> = raw.related.iter().zip(&d.related_paths).map(|(item, path)| {
            json!({
                "role": item.role.as_str(), "message": item.message, "path": path,
                "bytes": item.span.map(|s| [s.start, s.end]),
                "ir": item.ir.map(|ir| json!({
                    "function": ir.function, "block": ir.block, "instruction": ir.instruction,
                })),
            })
        }).collect();
            json!({
                "phase": raw.phase.as_str(), "category": raw.category.as_str(),
                "message": raw.message, "notes": raw.notes, "related": related,
            })
        });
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
        data,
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
    pub completion: Option<navigation::completion::Provider>,
    pub scheduler: Scheduler,
    pub caps: PublishDiagnosticsClientCapabilities,
    pub proof_diagnostics: BTreeMap<String, Vec<Diagnostic>>,
    pub proof_revision: Option<u64>,
    pub proof_observed: Vec<(std::path::PathBuf, Option<zil_base::Fingerprint>)>,
}

impl Client {
    pub fn load_manifest(&mut self, root: &Uri) -> Result<(), String> {
        let Ok(root) = file_path(root) else {
            return Ok(());
        };
        let path = Path::new(&root).join("Zil.toml");
        if !path.is_file() {
            return Ok(());
        }
        let mut options = CompileOptions::default();
        let project = ProjectManifest::open(&path, &options.limits).map_err(|errors| {
            errors
                .iter()
                .map(|d| format!("{} {}", d.code, d.message))
                .collect::<Vec<_>>()
                .join("\n")
        })?;
        self.scheduler.entries.get_or_insert_with(|| {
            Arc::new(
                std::iter::once(&project.entry)
                    .chain(&project.tests)
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect(),
            )
        });
        options.project = Some(Arc::new(project));
        self.scheduler.workspace.configure(options);
        Ok(())
    }

    pub fn configure(&mut self, options: Option<&serde_json::Value>) -> Result<(), String> {
        if let Some(entries) = options.and_then(|v| v.pointer("/zil/entries")) {
            let uris: Vec<Uri> =
                serde_json::from_value(entries.clone()).map_err(|e| e.to_string())?;
            if uris.is_empty() {
                return Err("expected at least one ZIL entry URI".into());
            }
            self.scheduler.entries = Some(Arc::new(
                uris.iter().map(file_path).collect::<Result<_, _>>()?,
            ));
        }
        Ok(())
    }

    pub(super) fn resolve_uri(&self, path: &str) -> Option<Uri> {
        self.scheduler
            .buffers
            .get(path)
            .map(|b| b.uri.clone())
            .or_else(|| self.scheduler.sidecar_uris.get(path).cloned())
            .or_else(|| disk_uri(path))
    }

    pub(super) fn publish(&mut self, send: &mut SendMessage) -> io::Result<()> {
        let cur_rev = self.scheduler.workspace.revision();
        let proof_matches = self.proof_revision == Some(cur_rev);
        let proof_diagnostics = &self.proof_diagnostics;
        let caps = &self.caps;
        let state = &mut self.scheduler;
        let mut result = Ok(());
        state.workspace.publish(|p| {
            let resolve = |path: &str| {
                state
                    .buffers
                    .get(path)
                    .map(|b| b.uri.clone())
                    .or_else(|| state.sidecar_uris.get(path).cloned())
                    .or_else(|| disk_uri(path))
            };
            let Some(uri) = resolve(&p.path) else {
                return;
            };
            let version = p.version.filter(|_| caps.version_support == Some(true));
            let mut items: Vec<Diagnostic> = p
                .diagnostics
                .iter()
                .filter_map(|d| diagnostic(d, caps, resolve))
                .collect();
            if proof_matches && let Some(extra) = proof_diagnostics.get(&p.path) {
                items.extend(extra.iter().cloned());
            }
            let params = PublishDiagnosticsParams::new(uri, items, version);
            if result.is_ok() {
                result = send(
                    Notification::new("textDocument/publishDiagnostics".into(), params).into(),
                );
            }
        });
        result
    }

    pub(super) fn publish_proof_diagnostics(
        &mut self,
        revision: u64,
        next: BTreeMap<String, Vec<Diagnostic>>,
        observed: Vec<(std::path::PathBuf, Option<zil_base::Fingerprint>)>,
        send: &mut SendMessage,
    ) -> io::Result<()> {
        let mut touched: BTreeSet<String> = self.proof_diagnostics.keys().cloned().collect();
        touched.extend(next.keys().cloned());
        self.proof_diagnostics = next;
        self.proof_revision = Some(revision);
        self.proof_observed = observed;
        for path in touched {
            self.republish_path(&path, send)?;
        }
        Ok(())
    }

    pub(super) fn clear_proof_diagnostics(&mut self, send: &mut SendMessage) -> io::Result<bool> {
        let had = !self.proof_diagnostics.is_empty()
            || self.proof_revision.is_some()
            || !self.proof_observed.is_empty();
        let touched: Vec<String> = self.proof_diagnostics.keys().cloned().collect();
        self.proof_diagnostics.clear();
        self.proof_revision = None;
        self.proof_observed.clear();
        for path in touched {
            self.republish_path(&path, send)?;
        }
        Ok(had)
    }

    /// Checks every `.zil` and `.zilp` path observed (or probed absent) during the last
    /// published proof against `view`. Any content change, creation, or deletion invalidates
    /// the cached proof state.
    pub(super) fn has_proof_input_drift(&self, view: &dyn zil_driver::InputView) -> bool {
        if self.proof_revision.is_none() || self.proof_observed.is_empty() {
            return false;
        }
        let max_bytes = self
            .scheduler
            .workspace
            .configuration()
            .limits
            .max_source_bytes;
        for (path, expected_fp) in &self.proof_observed {
            match expected_fp {
                None => {
                    if matches!(
                        view.file_state(path),
                        zil_driver::InputFileState::Overlay | zil_driver::InputFileState::Disk
                    ) {
                        return true;
                    }
                }
                Some(fp) => match view.read_file(path, max_bytes) {
                    Ok(src) => {
                        if zil_base::Fingerprint::of(src.text.as_bytes()) != *fp {
                            return true;
                        }
                    }
                    Err(_) => return true,
                },
            }
        }
        false
    }

    fn republish_path(&self, path: &str, send: &mut SendMessage) -> io::Result<()> {
        let Some(uri) = self.resolve_uri(path) else {
            return Ok(());
        };
        let (version, layer1) = self.scheduler.workspace.active_publication(path);
        let version = version.filter(|_| self.caps.version_support == Some(true));
        let mut items: Vec<Diagnostic> = layer1
            .iter()
            .filter_map(|d| diagnostic(d, &self.caps, |p| self.resolve_uri(p)))
            .collect();
        if self.proof_revision == Some(self.scheduler.workspace.revision())
            && let Some(extra) = self.proof_diagnostics.get(path)
        {
            items.extend(extra.iter().cloned());
        }
        let params = PublishDiagnosticsParams::new(uri, items, version);
        send(Notification::new("textDocument/publishDiagnostics".into(), params).into())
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
                            d.raw.code,
                            details(&d, |_| None).0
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
                if is_proof_sidecar(&path) {
                    self.scheduler.sidecar_uris.remove(&path);
                } else {
                    self.scheduler.closed(&path);
                }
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
                if is_proof_sidecar(&path) {
                    // Keep unsaved `.zilp` content in the workspace overlay without scheduling
                    // standalone Layer-1 `.zil` Parse/Verify on the sidecar itself.
                    self.scheduler.sidecar_uris.insert(path, doc.uri);
                } else {
                    self.scheduler.edited(path, doc.uri);
                }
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
                if is_proof_sidecar(&path) {
                    self.scheduler.sidecar_uris.insert(path, doc.uri);
                } else {
                    self.scheduler.edited(path, doc.uri);
                }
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

#[cfg(test)]
mod tests {
    use super::*;
    use zil_base::{DiagnosticIrLocation, DiagnosticRole, FileId, Phase, Span};
    use zil_ide::Unlocated;

    #[test]
    fn related_evidence_uses_its_own_uri_or_text_without_inventing_a_location() {
        let mut raw = zil_base::Diagnostic::error(
            Phase::Analyze,
            "E",
            Some(Span::new(FileId(0), 0, 1)),
            "conflict",
        )
        .with_note("use later");
        raw.relate(
            DiagnosticRole::BorrowCreated,
            Some(Span::new(FileId(4), 8, 10)),
            Some(DiagnosticIrLocation {
                function: 1,
                block: None,
                instruction: None,
            }),
            "origin",
        );
        raw.relate(DiagnosticRole::LaterUse, None, None, "at return");
        let pos = |line, character| Point { line, character };
        let d = EditorDiagnostic {
            raw,
            range: Ok(pos(0, 0)..pos(0, 1)),
            related: vec![Ok(pos(1, 3)..pos(1, 5)), Err(Unlocated::NoSpan)],
            related_paths: vec![Some("model".into()), None],
        };
        let caps = PublishDiagnosticsClientCapabilities {
            related_information: Some(true),
            data_support: Some(true),
            ..Default::default()
        };
        let uri: Uri = "file:///model%20one.zil".parse().unwrap();
        let result = diagnostic(&d, &caps, |path| (path == "model").then(|| uri.clone())).unwrap();
        let links = result.related_information.unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].location.uri, uri);
        assert_eq!(
            links[0].location.range,
            Range::new(Position::new(1, 3), Position::new(1, 5))
        );
        assert_eq!(links[0].message, "borrow_created: origin");
        assert_eq!(result.message, "conflict\nuse later\nlater_use: at return");
        let data = result.data.unwrap();
        assert_eq!(data["related"][0]["ir"]["function"], 1);
        assert_eq!(data["related"][0]["bytes"], json!([8, 10]));
        let text = diagnostic(&d, &Default::default(), |_| panic!()).unwrap();
        assert!(text.data.is_none() && text.related_information.is_none());
        assert!(text.message.contains("borrow_created: origin (model:2:4)"));
        assert_eq!(
            diagnostic(&d, &caps, |_| None).unwrap().message,
            text.message
        );
    }
}
