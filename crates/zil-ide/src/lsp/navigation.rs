use super::{Client, disk_uri, point, range};
use lsp_server::{ErrorCode, Request, RequestId, Response};
use lsp_types::{Location, Range, TextDocumentPositionParams};
use serde_json::json;
use std::{collections::BTreeMap, sync::Arc};
use zil_driver::{CancellationToken, SourceIdentity};
use zil_ide::{Document, ProjectSnapshot};

#[derive(PartialEq, Debug)]
enum Kind {
    Definition,
    Hover,
}

struct Query {
    id: RequestId,
    kind: Kind,
    path: String,
    offset: usize,
    input: ProjectSnapshot,
    cancel: CancellationToken,
}

#[derive(Default)]
struct Pending(BTreeMap<RequestId, Arc<Query>>);

impl Pending {
    fn start(&mut self, client: &Client, req: Request) -> Result<Arc<Query>, Response> {
        let error =
            |code: ErrorCode, msg: &str| Response::new_err(req.id.clone(), code as i32, msg.into());
        let kind = match req.method.as_str() {
            "textDocument/definition" => Kind::Definition,
            "textDocument/hover" => Kind::Hover,
            _ => return Err(error(ErrorCode::MethodNotFound, "unsupported query")),
        };
        let params: TextDocumentPositionParams = serde_json::from_value(req.params)
            .map_err(|_| error(ErrorCode::InvalidParams, "invalid document position"))?;
        let path = super::file_path(&params.text_document.uri)
            .map_err(|e| error(ErrorCode::InvalidParams, &e))?;
        let ws = &client.scheduler.workspace;
        let offset = ws
            .snapshot(&path)
            .ok()
            .and_then(|d| d.offset_lsp(point(params.position)))
            .ok_or_else(|| error(ErrorCode::InvalidParams, "invalid cursor"))?;
        if self.0.contains_key(&req.id) {
            return Err(error(ErrorCode::InvalidRequest, "request ID in use"));
        }
        let q = Arc::new(Query {
            id: req.id,
            kind,
            path,
            offset,
            input: ws.project_snapshot(),
            cancel: CancellationToken::new(),
        });
        self.0.insert(q.id.clone(), q.clone());
        Ok(q)
    }

    fn changed(&self, client: &Client) {
        for q in self.0.values() {
            if q.input.revision() != client.scheduler.workspace.revision() {
                q.cancel.cancel();
            }
        }
    }

    fn cancel(&mut self, note: lsp_server::Notification) -> Option<Response> {
        if note.method != "$/cancelRequest" {
            return None;
        }
        let id: RequestId = serde_json::from_value(note.params.get("id")?.clone()).ok()?;
        self.0.remove(&id)?.cancel.cancel();
        Some(Response::new_err(
            id,
            ErrorCode::RequestCanceled as i32,
            "request cancelled".into(),
        ))
    }

    fn finish(
        &mut self,
        client: &Client,
        q: &Arc<Query>,
        render: impl FnOnce() -> Option<serde_json::Value>,
    ) -> Option<Response> {
        // A cancelled request can return after the client has reused its ID.
        if !Arc::ptr_eq(self.0.get(&q.id)?, q) {
            return None;
        }
        self.0.remove(&q.id);
        let id = q.id.clone();
        Some(
            if q.input.revision() != client.scheduler.workspace.revision() {
                Response::new_err(
                    id,
                    ErrorCode::ContentModified as i32,
                    "workspace changed".into(),
                )
            } else if q.cancel.is_cancelled() {
                Response::new_err(
                    id,
                    ErrorCode::RequestCanceled as i32,
                    "request cancelled".into(),
                )
            } else {
                Response::new_ok(id, render())
            },
        )
    }
}

fn selection(doc: &Document, bytes: std::ops::Range<usize>) -> Option<Range> {
    (bytes.start <= bytes.end).then_some(())?;
    Some(range(
        &(doc.position(bytes.start)?..doc.position(bytes.end)?),
    ))
}

impl Query {
    fn definition(
        &self,
        client: &Client,
        source: &SourceIdentity,
        bytes: std::ops::Range<usize>,
    ) -> Option<Location> {
        let doc = self.input.source_document(source)?;
        let uri = client
            .scheduler
            .buffers
            .get(&source.display_path)
            .map(|b| b.uri.clone())
            .or_else(|| disk_uri(&source.display_path))?;
        Some(Location::new(uri, selection(&doc, bytes)?))
    }

    fn hover(&self, bytes: std::ops::Range<usize>, display: &str) -> Option<serde_json::Value> {
        let zil_ide::FileInput::Buffer(doc) = self.input.input(&self.path) else {
            return None;
        };
        Some(
            json!({"contents":{"kind":"plaintext","value":display}, "range":selection(doc, bytes)?}),
        )
    }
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
        let loc = q.definition(&c, src, start..start + 4).unwrap();
        assert_eq!(
            super::super::file_path(&loc.uri).unwrap(),
            dep.to_str().unwrap()
        );
        assert_eq!(
            (loc.range.start.character, loc.range.end.character),
            (15, 19)
        );
        assert!(q.definition(&c, src, 3..5).is_none());
        assert!(
            pending
                .finish(&c, &q, || Some(json!(loc)))
                .unwrap()
                .response_result
                .is_ok()
        );
        let q = pending
            .start(&c, request(2, "hover", &uri, 1, col))
            .unwrap();
        assert_eq!(q.kind, Kind::Hover);
        let value = pending
            .finish(&c, &q, || q.hover(byte..byte + 4, "T<&>"))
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
        assert!(p.finish(&c, &old, || panic!()).is_none());
        assert_eq!(
            p.finish(&c, &new, || None)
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
            p.changed(&c);
            assert!(q.cancel.is_cancelled());
            assert_eq!(
                p.finish(&c, &q, || panic!())
                    .unwrap()
                    .response_result
                    .unwrap_err()
                    .code,
                -32801
            );
        }
    }
}
