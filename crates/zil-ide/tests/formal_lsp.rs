#![cfg(feature = "lsp")]
#![forbid(unsafe_code)]
//! Integration tests for `#302`-isolated formal LSP (`zil/prove` & `zil/proveStatus`).
//!
//! - Without `--features formal`: verifies `zil-lsp` cleanly reports `featureEnabled: false`
//!   and rejects `zil/prove` with zero `zil-prove` linkage.
//! - With `--features formal`:
//!   1. Verifies exact verdict & obligation parity between `zil_driver::prove_input_view`
//!      and real `zil-lsp` `zil/prove` over identical unsaved `.zil` + `.zilp` snapshots.
//!   2. Verifies solver-free formal rename/references across unopened `.zilp` sidecars.
//!   3. Executes `crates/zil-ide/tests/formal-lsp.mjs` against the real compiled `zil-lsp`
//!      binary covering zero-overhead ordinary projects, unopened `.zilp` sidecars, Item 12
//!      provider-edit late-reply staleness rejection, and cooperative `$/cancelRequest`.

use lsp_server::Message;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

struct LspHarness {
    child: Child,
    rx: Receiver<Message>,
    root: PathBuf,
    req_id: i32,
}

impl Drop for LspHarness {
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

fn file_uri(path: &std::path::Path) -> String {
    let p = path.to_str().unwrap().replace('\\', "/");
    format!("file:///{}", p.trim_start_matches('/'))
}

impl LspHarness {
    fn start(tag: &str, files: &[(&str, &str)]) -> Self {
        let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "zil-formal-lsp-rs-{tag}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let root = fs::canonicalize(&root).unwrap();
        for (name, content) in files {
            fs::write(root.join(name), content).unwrap();
        }
        let mut child = Command::new(env!("CARGO_BIN_EXE_zil-lsp"))
            .current_dir(&root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn zil-lsp");
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            while let Ok(Some(msg)) = Message::read(&mut output) {
                if tx.send(msg).is_err() {
                    break;
                }
            }
        });
        let mut harness = Self {
            child,
            rx,
            root,
            req_id: 0,
        };
        let init_resp = harness.request(
            "initialize",
            json!({
                "rootUri": file_uri(&harness.root),
                "capabilities": { "textDocument": { "publishDiagnostics": { "versionSupport": true } } }
            }),
        );
        assert!(init_resp["result"]["capabilities"].is_object());
        harness.notify("initialized", json!({}));
        harness
    }

    fn send(&mut self, msg: Value) {
        self.child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(&frame(msg))
            .unwrap();
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({ "method": method, "params": params }));
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.req_id += 1;
        let id = self.req_id;
        self.send(json!({ "id": id, "method": method, "params": params }));
        loop {
            let msg = self
                .rx
                .recv_timeout(Duration::from_secs(20))
                .expect("LSP response timeout");
            if let Message::Response(r) = msg
                && r.id == lsp_server::RequestId::from(id)
            {
                return match r.response_result {
                    Ok(v) => json!({ "id": id, "result": v }),
                    Err(e) => {
                        json!({ "id": id, "error": { "code": e.code, "message": e.message } })
                    }
                };
            }
        }
    }

    fn shutdown(mut self) {
        let resp = self.request("shutdown", Value::Null);
        assert_eq!(resp["result"], Value::Null);
        self.notify("exit", Value::Null);
        let status = self.child.wait().expect("wait exit");
        assert!(status.success());
    }
}

#[cfg(not(feature = "formal"))]
#[test]
fn non_formal_lsp_build_cleanly_reports_feature_disabled_without_zil_prove() {
    let src = "pub fn main() -> i32 { return 0; }\n";
    let mut s = LspHarness::start("non-formal", &[("main.zil", src)]);
    let uri = file_uri(&s.root.join("main.zil"));

    let status = s.request("zil/proveStatus", json!({}));
    assert_eq!(status["result"]["featureEnabled"], false);
    assert_eq!(status["result"]["workerSpawned"], false);

    let prove = s.request("zil/prove", json!({ "textDocument": { "uri": uri } }));
    assert!(
        prove["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("formal verification feature not enabled")),
        "expected clean disabled-feature error: {prove}"
    );
    s.shutdown();
}

#[cfg(feature = "formal")]
#[test]
fn formal_lsp_matches_prove_input_view_verdict_and_obligation_parity() {
    let disk_zil = "pub fn add_one(x: i64) -> i64 {\n    return x + 1;\n}\npub fn main() -> i32 {\n    return 0;\n}\n";
    let unsaved_zilp = "#spec add_one {\n    requires 0 <= x && x < 100\n    no_trap\n    ensures result == x + 1 && result > 0\n}\n";

    let mut s = LspHarness::start("parity", &[("main.zil", disk_zil)]);
    let main_path = s.root.join("main.zil");
    let zilp_path = s.root.join("main.zilp");
    let main_uri = file_uri(&main_path);
    let zilp_uri = file_uri(&zilp_path);

    // Open `.zil` and an unsaved `.zilp` overlay (not written to disk!).
    s.notify(
        "textDocument/didOpen",
        json!({
            "textDocument": { "uri": main_uri, "languageId": "zil", "version": 1, "text": disk_zil }
        }),
    );
    s.notify(
        "textDocument/didOpen",
        json!({
            "textDocument": { "uri": zilp_uri, "languageId": "zilp", "version": 1, "text": unsaved_zilp }
        }),
    );

    // Query LSP `zil/prove` under `strict-hybrid`.
    let lsp_resp = s.request(
        "zil/prove",
        json!({
            "textDocument": { "uri": main_uri },
            "policy": "strict-hybrid"
        }),
    );
    assert!(lsp_resp["error"].is_null(), "unexpected error: {lsp_resp}");

    // Run `zil_driver::prove_input_view` directly on the EXACT same OverlayInputView snapshot!
    let overlay = zil_driver::OverlayInputView::with_disk_fallback(
        2,
        [
            (
                main_path.clone(),
                zil_driver::OverlayEntry::text(disk_zil, Some(1)),
            ),
            (
                zilp_path.clone(),
                zil_driver::OverlayEntry::text(unsaved_zilp, Some(1)),
            ),
        ],
    );
    let opts = zil_driver::ProveOptions {
        policy: Some(zil_driver::ProofPolicy::StrictHybrid),
        solver: zil_driver::SmtSolver::Cvc5,
        strict: true,
        ..zil_driver::ProveOptions::default()
    };
    let direct = zil_driver::prove_input_view(&main_path, &overlay, &opts, None)
        .expect("direct prove_input_view must succeed");

    // Exact verdict & per-obligation parity!
    assert_eq!(
        lsp_resp["result"]["verdict"].as_str(),
        Some(direct.policy_verdict().as_str())
    );
    assert_eq!(
        lsp_resp["result"]["policy"].as_str(),
        Some(direct.policy.as_str())
    );
    let lsp_obs = lsp_resp["result"]["obligations"]
        .as_array()
        .expect("obligations array");
    assert_eq!(lsp_obs.len(), direct.trust_ledger.obligations.len());
    for (lsp_o, direct_o) in lsp_obs.iter().zip(&direct.trust_ledger.obligations) {
        assert_eq!(lsp_o["name"].as_str(), Some(direct_o.name.as_str()));
        assert_eq!(lsp_o["status"].as_str(), Some(direct_o.status.as_str()));
    }

    s.shutdown();
}

#[cfg(feature = "formal")]
#[test]
fn formal_lsp_solver_free_rename_and_references_across_unopened_zilp() {
    let main_zil = "pub fn calc_val(x: i64) -> i64 {\n    return x + 1;\n}\npub fn main() -> i32 {\n    let y = calc_val(5);\n    return 0;\n}\n";
    let main_zilp = "#spec calc_val {\n    requires x >= 0\n    ensures result == old(x) + 1\n    ensures forall k: i64, (k == x) ==> (result > k)\n}\n";

    let mut s = LspHarness::start(
        "rename-zilp",
        &[("main.zil", main_zil), ("main.zilp", main_zilp)],
    );
    let main_uri = file_uri(&s.root.join("main.zil"));
    let zilp_uri = file_uri(&s.root.join("main.zilp"));

    // Open ONLY `main.zil` — leave `main.zilp` UNOPENED on disk!
    s.notify(
        "textDocument/didOpen",
        json!({
            "textDocument": { "uri": main_uri, "languageId": "zil", "version": 1, "text": main_zil }
        }),
    );

    // 1. References for `calc_val` (line 0, char 8) must include the unopened `.zilp` occurrence!
    let refs = s.request(
        "textDocument/references",
        json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 0, "character": 8 },
            "context": { "includeDeclaration": true }
        }),
    );
    let ref_arr = refs["result"].as_array().expect("references array");
    assert!(
        ref_arr
            .iter()
            .any(|loc| loc["uri"].as_str() == Some(zilp_uri.as_str())),
        "references MUST include unopened .zilp sidecar: {ref_arr:?}"
    );

    // 2. Rename `calc_val` -> `compute_val` must edit BOTH `main.zil` AND unopened `main.zilp`!
    let ren = s.request(
        "textDocument/rename",
        json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 0, "character": 8 },
            "newName": "compute_val"
        }),
    );
    let doc_changes = ren["result"]["documentChanges"]
        .as_array()
        .expect("workspace edit documentChanges");
    let edited_uris: Vec<&str> = doc_changes
        .iter()
        .filter_map(|dc| dc.pointer("/textDocument/uri").and_then(Value::as_str))
        .collect();
    assert!(
        edited_uris.contains(&main_uri.as_str()) && edited_uris.contains(&zilp_uri.as_str()),
        "rename MUST update both .zil and unopened .zilp: {ren}"
    );

    // 3. Rename parameter `x` -> `k` MUST be rejected (capture guard against quantifier `forall (k: i64)`)!
    let capture = s.request(
        "textDocument/rename",
        json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 0, "character": 16 },
            "newName": "k"
        }),
    );
    assert!(
        capture["error"].is_object(),
        "renaming parameter `x` to quantifier-bound `k` MUST be rejected by capture guard: {capture}"
    );

    // 4. Rename parameter `x` -> `result` MUST be rejected (implicit `result` guard in ensures)!
    let implicit_result = s.request(
        "textDocument/rename",
        json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 0, "character": 16 },
            "newName": "result"
        }),
    );
    assert!(
        implicit_result["error"].is_object(),
        "renaming parameter `x` to implicit `result` MUST be rejected: {implicit_result}"
    );

    // 5. Ordinary rename/references MUST NOT spawn the formal proof worker!
    let status = s.request("zil/proveStatus", json!({}));
    assert_eq!(
        status["result"]["workerSpawned"], false,
        "solver-free formal rename/references MUST NOT spawn zil-formal worker"
    );

    s.shutdown();
}

#[cfg(feature = "formal")]
#[test]
fn formal_lsp_mjs_end_to_end_suite_passes() {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/formal-lsp.mjs");
    let lsp_bin = env!("CARGO_BIN_EXE_zil-lsp");
    let run = Command::new("node")
        .arg(&script)
        .arg(lsp_bin)
        .output()
        .expect("run node formal-lsp.mjs");
    let stdout = String::from_utf8_lossy(&run.stdout);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        run.status.success(),
        "formal-lsp.mjs failed (status {:?}):\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}",
        run.status.code()
    );
}
