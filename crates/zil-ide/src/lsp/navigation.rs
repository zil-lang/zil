use super::{Client, disk_uri, point, range};
use lsp_server::{ErrorCode, Request, RequestId, Response};
use lsp_types::{Location, Range, TextDocumentPositionParams};
use serde_json::json;
use std::collections::{BTreeSet, VecDeque};
use std::sync::Arc;
use zil_driver::{CancellationToken, CompileOptions};
use zil_ide::{Document, ProjectSnapshot};

#[derive(PartialEq, Debug)]
pub enum Kind {
    Definition,
    Hover,
    Completion(lsp_types::CompletionTriggerKind),
}

pub struct Query {
    id: RequestId,
    pub kind: Kind,
    pub path: String,
    pub offset: usize,
    pub input: ProjectSnapshot,
    pub config: Arc<CompileOptions>,
    pub entries: Option<Arc<BTreeSet<String>>>,
    pub cancel: CancellationToken,
    pub completion: Option<completion::Provider>,
}

impl Query {
    pub fn options(&self) -> CompileOptions {
        CompileOptions {
            cancellation: self.cancel.clone(),
            ..(*self.config).clone()
        }
    }
}

#[derive(PartialEq, Debug)]
pub enum Hit {
    Definition { path: String, range: Range },
    Hover { label: String, range: Range },
    Completion(completion::Projected),
}

pub type Answer = Result<Option<Hit>, ErrorCode>;

#[derive(Default)]
pub struct Pending(VecDeque<Arc<Query>>);

#[path = "completion.rs"]
pub mod completion;

fn cursor(client: &Client, params: TextDocumentPositionParams) -> Result<(String, usize), String> {
    let uri = params.text_document.uri;
    // Keep cursor motion off the filesystem, including URI aliases bound at didOpen.
    let ws = &client.scheduler.workspace;
    let mut path = super::decoded_path(&uri)?;
    if !client.scheduler.buffers.contains_key(&path)
        && let Some((bound, _)) = client.scheduler.buffers.iter().find(|(_, b)| b.uri == uri)
    {
        path = bound.clone();
    }
    let offset = ws
        .snapshot(&path)
        .ok()
        .and_then(|d| d.offset_lsp(point(params.position)))
        .ok_or("invalid cursor")?;
    Ok((path, offset))
}

impl Pending {
    pub fn front(&self) -> Option<&Arc<Query>> {
        self.0.front()
    }

    pub fn start(&mut self, client: &Client, req: Request) -> Result<Arc<Query>, Response> {
        let error =
            |code: ErrorCode, msg: &str| Response::new_err(req.id.clone(), code as i32, msg.into());
        let (kind, params) = match req.method.as_str() {
            "textDocument/completion" if client.completion.is_some() => {
                let (trigger, params) = completion::params(req.params)
                    .ok_or_else(|| error(ErrorCode::InvalidParams, "invalid completion request"))?;
                (Kind::Completion(trigger), params)
            }
            "textDocument/definition" | "textDocument/hover" => {
                let kind = if req.method == "textDocument/hover" {
                    Kind::Hover
                } else {
                    Kind::Definition
                };
                let params = serde_json::from_value(req.params)
                    .map_err(|_| error(ErrorCode::InvalidParams, "invalid document position"))?;
                (kind, params)
            }
            _ => return Err(error(ErrorCode::MethodNotFound, "unsupported query")),
        };
        let (path, offset) =
            cursor(client, params).map_err(|e| error(ErrorCode::InvalidParams, &e))?;
        let ws = &client.scheduler.workspace;
        if self.0.iter().any(|q| q.id == req.id) {
            return Err(error(ErrorCode::InvalidRequest, "request ID in use"));
        }
        if self.0.len() >= 128 {
            return Err(error(ErrorCode::RequestFailed, "navigation queue full"));
        }
        let q = Arc::new(Query {
            id: req.id,
            kind,
            path,
            offset,
            input: ws.project_snapshot(),
            config: ws.configuration(),
            entries: client.scheduler.entries.clone(),
            cancel: CancellationToken::new(),
            completion: client.completion,
        });
        self.0.push_back(q.clone());
        Ok(q)
    }

    pub fn cancel(&mut self, note: lsp_server::Notification) -> Option<Response> {
        let id: RequestId = serde_json::from_value(note.params.get("id")?.clone()).ok()?;
        let index = self.0.iter().position(|q| q.id == id)?;
        self.0.remove(index)?.cancel.cancel();
        Some(Response::new_err(
            id,
            ErrorCode::RequestCanceled as i32,
            "request cancelled".into(),
        ))
    }

    pub fn clear(
        &mut self,
        reason: ErrorCode,
        send: &mut super::SendMessage,
    ) -> std::io::Result<()> {
        for q in self.0.drain(..) {
            q.cancel.cancel();
            send(
                Response::new_err(q.id.clone(), reason as i32, "navigation superseded".into())
                    .into(),
            )?;
        }
        Ok(())
    }

    pub fn finish(&mut self, client: &Client, q: &Arc<Query>, answer: Answer) -> Option<Response> {
        // A cancelled request can return after the client has reused its ID.
        if !Arc::ptr_eq(self.front()?, q) {
            return None;
        }
        self.0.pop_front();
        let id = q.id.clone();
        let ws = &client.scheduler.workspace;
        if q.input.revision() != ws.revision() || !Arc::ptr_eq(&q.config, &ws.configuration()) {
            return Some(Response::new_err(
                id,
                ErrorCode::ContentModified as i32,
                "workspace changed".into(),
            ));
        }
        if q.cancel.is_cancelled() || q.config.cancellation.is_cancelled() {
            return Some(Response::new_err(
                id,
                ErrorCode::RequestCanceled as i32,
                "request cancelled".into(),
            ));
        }
        Some(match answer {
            Err(code) => Response::new_err(id, code as i32, "navigation unavailable".into()),
            Ok(None) => Response::new_ok(id, ()),
            Ok(Some(Hit::Completion(result))) => Response::new_ok(id, result.list),
            Ok(Some(Hit::Definition { path, range })) => {
                let uri = client
                    .scheduler
                    .buffers
                    .get(&path)
                    .map(|b| b.uri.clone())
                    .or_else(|| disk_uri(&path));
                Response::new_ok(id, uri.map(|uri| Location::new(uri, range)))
            }
            Ok(Some(Hit::Hover { label, range })) => Response::new_ok(
                id,
                json!({
                    "contents":{"kind":"plaintext","value":label},"range":range
                }),
            ),
        })
    }
}

pub fn selection(doc: &Document, bytes: std::ops::Range<usize>) -> Option<Range> {
    (bytes.start <= bytes.end).then_some(())?;
    Some(range(
        &(doc.position(bytes.start)?..doc.position(bytes.end)?),
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    use zil_ide::{DiskChange, EditorSession};

    fn request(id: i32, method: &str, uri: &lsp_types::Uri, line: u32, character: u32) -> Request {
        Request::new(
            id.into(),
            format!("textDocument/{method}"),
            json!({
                "textDocument":{"uri":uri}, "position":{ "line":line,"character":character }
            }),
        )
    }

    #[test]
    fn utf16_projection_uses_the_report_even_if_disk_has_changed() {
        let dir = std::env::temp_dir().join(format!("zil nav 雪😀 # %-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let path = dir.join("main.zil");
        let path = path.to_str().unwrap();
        let dep = dir.join("model.zil");
        let text = "import model;\r\nfn main() -> i32 { /*中😀*/ model.read() }";
        let model = "/*雪😀*/ pub fn read() -> i32 { 7 }";
        std::fs::write(&dep, model).unwrap();
        let uri = disk_uri(path).unwrap();
        let mut c = Client::default();
        c.scheduler.workspace.open(path, 7, text).unwrap();
        let reply = c
            .scheduler
            .workspace
            .request_project(path)
            .unwrap()
            .run(&mut EditorSession::new());
        let result = reply.report().project().unwrap();
        let src = result.sources.values().find(|s| s.path == dep).unwrap();
        std::fs::write(&dep, "changed").unwrap();
        let mut pending = Pending::default();
        let byte = text.find("read").unwrap();
        let col = text[..byte]
            .split_once('\n')
            .unwrap()
            .1
            .encode_utf16()
            .count() as u32;
        let q = pending
            .start(&c, request(1, "definition", &uri, 1, col))
            .unwrap();
        assert_eq!(q.kind, Kind::Definition);
        assert_eq!(q.offset, byte);
        let start = model.find("read").unwrap();
        let doc = q.input.source_document(src).unwrap();
        let target = Hit::Definition {
            path: src.display_path.clone(),
            range: selection(&doc, start..start + 4).unwrap(),
        };
        let reply = pending.finish(&c, &q, Ok(Some(target))).unwrap();
        let loc: Location = serde_json::from_value(reply.response_result.unwrap()).unwrap();
        assert_eq!(
            super::super::file_path(&loc.uri).unwrap(),
            dep.to_str().unwrap()
        );
        assert_eq!(
            (loc.range.start.character, loc.range.end.character),
            (15, 19)
        );
        assert!(selection(&doc, 3..5).is_none());
        let q = pending
            .start(&c, request(2, "hover", &uri, 1, col))
            .unwrap();
        assert_eq!(q.kind, Kind::Hover);
        let value = pending
            .finish(
                &c,
                &q,
                Ok(Some(Hit::Hover {
                    label: "T<&>".into(),
                    range: selection(
                        &c.scheduler.workspace.snapshot(path).unwrap(),
                        byte..byte + 4,
                    )
                    .unwrap(),
                })),
            )
            .unwrap()
            .response_result
            .unwrap();
        assert_eq!(
            value["contents"],
            json!({"kind":"plaintext","value":"T<&>"})
        );
        assert_eq!(value["range"]["start"]["character"], col);
        assert_eq!(value["range"]["end"]["character"], col + 4);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn queued_queries_share_entry_configuration_and_expire_together() {
        let mut c = Client::default();
        let uri = "file:///C:/work/main.zil".parse().unwrap();
        let path = super::super::file_path(&uri).unwrap();
        c.scheduler
            .workspace
            .open(&path, 1, "fn main() -> i32 { 1 }")
            .unwrap();
        c.scheduler.entries = Some(Arc::new(BTreeSet::from([path.clone()])));
        let mut pending = Pending::default();
        let mut queued = vec![];
        for id in [2, 3] {
            let q = pending.start(&c, request(id, "hover", &uri, 0, 4)).unwrap();
            assert_eq!(q.path, path);
            assert!(Arc::ptr_eq(
                q.entries.as_ref().unwrap(),
                c.scheduler.entries.as_ref().unwrap()
            ));
            assert!(Arc::ptr_eq(
                &q.config,
                &c.scheduler.workspace.configuration()
            ));
            queued.push(q);
        }
        c.scheduler.workspace.configure(CompileOptions::default());
        let mut sent = vec![];
        pending
            .clear(ErrorCode::ContentModified, &mut |m| {
                let lsp_server::Message::Response(r) = m else {
                    panic!("expected response")
                };
                assert_eq!(r.response_result.unwrap_err().code, -32801);
                sent.push(r.id);
                Ok(())
            })
            .unwrap();
        assert_eq!(sent, [2.into(), 3.into()]);
        for q in queued {
            assert!(q.cancel.is_cancelled());
            assert!(pending.finish(&c, &q, Ok(None)).is_none());
        }
    }

    #[test]
    fn cancelled_late_and_reopened_queries_cannot_answer_a_reused_id() {
        let mut c = Client::default();
        let uri = "file:///C:/work/main.zil".parse().unwrap();
        let path = super::super::file_path(&uri).unwrap();
        let mut p = Pending::default();
        c.scheduler.workspace.open(&path, 1, "😀").unwrap();
        let start = |p: &mut Pending, c: &Client| {
            p.start(c, request(11, "hover", &uri, 0, u32::MAX)).unwrap()
        };
        for (line, col) in [(0, 1), (1, 0)] {
            assert_eq!(
                p.start(&c, request(11, "hover", &uri, line, col))
                    .err()
                    .unwrap()
                    .response_result
                    .unwrap_err()
                    .code,
                -32602
            );
        }
        let old = start(&mut p, &c);
        assert_eq!(old.offset, 4);
        assert_eq!(
            p.cancel(lsp_server::Notification::new(
                "$/cancelRequest".into(),
                json!({"id":old.id})
            ))
            .unwrap()
            .response_result
            .unwrap_err()
            .code,
            -32800
        );
        assert!(old.cancel.is_cancelled());
        let new = start(&mut p, &c);
        assert!(p.finish(&c, &old, Ok(None)).is_none());
        assert_eq!(
            p.finish(&c, &new, Ok(None))
                .unwrap()
                .response_result
                .unwrap(),
            serde_json::Value::Null
        );
        for reopen in [false, true] {
            let q = start(&mut p, &c);
            let ws = &mut c.scheduler.workspace;
            if reopen {
                ws.close(&path).unwrap();
                ws.open(&path, 1, "😀").unwrap();
            } else {
                ws.files_changed(&[("model.zil".into(), DiskChange::Present)]);
            }

            assert_eq!(
                p.finish(&c, &q, Ok(None))
                    .unwrap()
                    .response_result
                    .unwrap_err()
                    .code,
                -32801
            );
        }
    }
}
