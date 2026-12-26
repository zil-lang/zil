#![cfg(feature = "lsp")]

use lsp_server::Message;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};
use zil_base::{FileId, ModuleId, SourceUnit};

const CLEAN: &str = "fn main() -> i32 { 42 }";
const TYPES: &str = "fn f() -> i32 { true }\nfn g() -> i32 { false }\nfn main() -> i32 { f()+g() }";
const LIMIT: Duration = Duration::from_secs(6);

struct Server {
    child: Child,
    rx: Receiver<Message>,
    root: PathBuf,
    uri: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn frame(mut msg: Value) -> Vec<u8> {
    msg["jsonrpc"] = json!("2.0");
    let body = serde_json::to_string(&msg).unwrap();
    format!("Content-Length: {}\r\n\r\n{body}", body.len()).into_bytes()
}

impl Server {
    fn start() -> Self {
        let root = std::env::temp_dir().join(format!("zil-stdio-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("中文 file.zil"), CLEAN).unwrap();
        let base = root
            .to_str()
            .unwrap()
            .replace('\\', "/")
            .replace('%', "%25")
            .replace(' ', "%20");
        let uri = format!(
            "file:///{}/{}",
            base.trim_start_matches('/'),
            "%E4%B8%AD%E6%96%87%20file.zil"
        );
        let mut child = Command::new(env!("CARGO_BIN_EXE_zil-lsp"))
            .current_dir(&root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            while let Some(msg) = Message::read(&mut output).unwrap() {
                if tx.send(msg).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            rx,
            root,
            uri,
        }
    }

    fn send(&mut self, bytes: &[u8]) {
        self.child.stdin.as_mut().unwrap().write_all(bytes).unwrap();
    }

    fn read(&self) -> Message {
        self.rx.recv_timeout(LIMIT).expect("server response")
    }

    fn published(&self, version: Option<i32>, codes: &[(&str, i32)]) -> Value {
        let Message::Notification(n) = self.read() else {
            panic!("expected publication")
        };
        assert_eq!(n.method, "textDocument/publishDiagnostics");
        assert_eq!(n.params["uri"], self.uri);
        assert_eq!(n.params["version"], json!(version));
        let items = n.params["diagnostics"].as_array().unwrap();
        assert_eq!(items.len(), codes.len(), "{items:?}");
        for (d, (code, severity)) in items.iter().zip(codes) {
            assert_eq!(d["code"], *code);
            assert_eq!(d["severity"], *severity);
            assert!(!d["message"].as_str().unwrap().is_empty());
        }
        assert_eq!(
            fs::read_to_string(self.root.join("中文 file.zil")).unwrap(),
            CLEAN
        );
        n.params
    }

    fn open(&self, text: &str) -> Vec<u8> {
        frame(
            json!({"method":"textDocument/didOpen","params":{"textDocument":{
                "uri":self.uri,"languageId":"zil","version":1,"text":text
            }}}),
        )
    }

    fn change(&mut self, version: i32, changes: Value) {
        self.send(&frame(json!({"method":"textDocument/didChange","params":{
            "textDocument":{"uri":self.uri,"version":version},"contentChanges":changes
        }})))
    }
}

#[test]
fn unsaved_incremental_diagnostics_over_split_and_concatenated_frames() {
    let mut s = Server::start();
    let init = frame(json!({"id":"begin","method":"initialize","params":{
        "capabilities":{"textDocument":{"publishDiagnostics":{"versionSupport":true}}}
    }}));
    s.send(&init[..6]);
    s.send(&init[6..]);
    let Message::Response(r) = s.read() else {
        panic!()
    };
    let result = r.response_result.unwrap();
    assert_eq!(result["capabilities"]["positionEncoding"], "utf-16");
    assert_eq!(result["capabilities"]["textDocumentSync"]["change"], 2);
    let open = s.open("fn main() -> i32 {\r\n    /*雪😀*/ missing\r\n}");
    let split = open.windows(4).position(|w| w == "😀".as_bytes()).unwrap() + 2;
    s.send(
        &[
            frame(json!({"method":"initialized","params":{}})),
            open[..split].to_vec(),
        ]
        .concat(),
    );
    assert!(matches!(s.read(),Message::Notification(n) if n.method=="window/logMessage"));
    s.send(&open[split..]);
    s.published(Some(1), &[]);
    let name = s.published(Some(1), &[("E-NAME-UNRESOLVED", 1)]);
    assert_eq!(
        name["diagnostics"][0]["range"],
        json!({
            "start":{"line":1,"character":12},"end":{"line":1,"character":19}
        })
    );
    let edit = |a, b, text: &str| {
        json!({"range":{
        "start":{"line":1,"character":a},"end":{"line":1,"character":b}
    },"text":text})
    };
    // The second edit bisects a surrogate pair. Reusing version 2 proves rollback.
    s.change(2, json!([edit(12, 19, "1"), edit(8, 8, " ")]));
    assert!(matches!(s.read(),Message::Notification(n) if n.method=="window/logMessage"));
    s.change(
        2,
        json!([
            edit(4, 4, "/*🌍*/ "),
            edit(19, 26, "7"),
            edit(1000, 1000, " ")
        ]),
    );
    s.published(Some(2), &[]);
    let types = [("E-TYPE-MISMATCH", 1); 2];
    s.change(3, json!([{"text":TYPES}]));
    s.published(Some(3), &[]);
    let both = s.published(Some(3), &types);
    for line in 0..2 {
        assert_eq!(both["diagnostics"][line]["range"]["start"]["line"], line);
    }
    s.change(4, json!([{"text":"fn main() -> i32 { let n = 5;; n }"}]));
    s.published(Some(4), &[("W-PARSE-REDUNDANT-SEMICOLON", 2)]);
    s.change(5, json!([{"text":"fn main() -> i32 { let n = ; 7 }"}]));
    s.published(Some(5), &[("E-PARSE-EXPRESSION", 1)]);
    let close =
        frame(json!({"method":"textDocument/didClose","params":{"textDocument":{"uri":s.uri}}}));
    s.send(&[close.clone(), s.open(TYPES)].concat());
    s.published(None, &[]);
    s.published(Some(1), &[]);
    s.published(Some(1), &types);
    s.change(2, json!([{"text":CLEAN}]));
    s.published(Some(2), &[]);
    let conflict = "fn main() -> i32 { var x = 10; let p = x^; x = 11; p.* }";
    let unit = SourceUnit::new(FileId(0), ModuleId(0), "main.zil", conflict);
    let errors = zil_ide::diagnostics(&unit);
    assert_eq!(errors.len(), 1);
    let error = &errors[0];
    assert_eq!(error.code, "E-SAFETY-SOLVE");
    s.change(3, json!([{"text":conflict}]));
    s.published(Some(3), &[]);
    if let Some(span) = error.span {
        let borrow = s.published(Some(3), &[("E-SAFETY-SOLVE", 1)]);
        let item = &borrow["diagnostics"][0];
        assert_eq!(&conflict[span.start..span.end], "x = 11;");
        assert_eq!(
            item["range"],
            json!({
                "start":{"line":0,"character":span.start},"end":{"line":0,"character":span.end}
            })
        );
        assert!(item["message"].as_str().unwrap().contains(&error.message));
    } else {
        assert!(
            matches!(s.read(), Message::Notification(n) if n.method == "window/logMessage" &&
            n.params["message"].as_str().unwrap().contains("E-SAFETY-SOLVE (no confirmed source range)"))
        );
    }
    s.send(
        &[
            close,
            frame(json!({"id":2,"method":"shutdown","params":null})),
        ]
        .concat(),
    );
    if error.span.is_some() {
        s.published(None, &[]);
    }
    assert!(
        matches!(s.read(),Message::Response(r) if matches!(r.response_result, Ok(Value::Null)))
    );
    s.send(&frame(json!({"method":"exit","params":null})));
    let start = Instant::now();
    while s.child.try_wait().unwrap().is_none() {
        assert!(start.elapsed() < LIMIT, "exit must not wait for stdin EOF");
        thread::sleep(Duration::from_millis(5));
    }
    assert!(s.child.wait().unwrap().success());
    assert_eq!(fs::read_dir(&s.root).unwrap().count(), 1);
    assert_eq!(
        fs::read_to_string(s.root.join("中文 file.zil")).unwrap(),
        CLEAN
    );
}
