use super::*;
use crate::protocol::{Client, disk_uri, navigation::Pending};
use lsp_server::Request;
use serde_json::json;
use std::fs;
use zil_ide::Outcome;

const MAIN: &str = "import model; fn main() -> i32 { model.read() }";
const GOOD: &str = "pub fn read() -> i32 { 1 }";
const BAD: &str = "// 雪😀\r\npub fn read() -> bool { true }";

struct Project {
    dir: PathBuf,
    client: Client,
    session: EditorSession,
    cache: Lookups,
}

impl Project {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("zil-query-{name}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let mut p = Self {
            dir: dir.canonicalize().unwrap(),
            client: Client::default(),
            session: EditorSession::new(),
            cache: Lookups::default(),
        };
        let mut options = CompileOptions::default();
        options.limits.max_source_bytes = 4096;
        p.client.completion = Some(completion::compiler_batch);
        p.client.scheduler.workspace.configure(options);
        let entries = ["a", "b", "c"].map(|name| p.path(name));
        p.client.scheduler.entries = Some(Arc::new(entries.into()));
        fs::write(p.path("model"), GOOD).unwrap();
        p
    }

    fn path(&self, name: &str) -> String {
        self.dir
            .join(format!("{name}.zil"))
            .to_str()
            .unwrap()
            .to_owned()
    }

    fn open(&mut self, name: &str, text: &str) {
        self.client
            .scheduler
            .workspace
            .open(&self.path(name), 1, text)
            .unwrap();
    }

    fn verify(&mut self, cancel: bool) -> Outcome {
        let path = self.path("a");
        let ws = &mut self.client.scheduler.workspace;
        let request = ws.request_project(&path).unwrap();
        if cancel {
            request.cancellation().cancel();
        }
        let result = request.run(&mut self.session);
        self.cache
            .reconcile(&path, result.report().project().unwrap());
        ws.finish(&result)
    }

    fn query(&mut self, name: &str, method: &str, requests: usize) -> Answer {
        let path = self.path(name);
        let doc = self.client.scheduler.workspace.snapshot(&path).unwrap();
        let req = Request::new(
            1.into(),
            format!("textDocument/{method}"),
            json!({
                "textDocument": {"uri": disk_uri(&path).unwrap()},
                "position": {"line": 0, "character": doc.text().find("read").unwrap()}
            }),
        );
        let q = Pending::default().start(&self.client, req).unwrap();
        let mut stats = Stats::default();
        let answer = self.cache.resolve(&mut self.session, &q, &mut stats);
        assert_eq!(
            (stats.requests, stats.verify_requests),
            (requests, 0),
            "{method} {name}"
        );
        answer
    }

    fn hover(&mut self, name: &str, requests: usize) -> String {
        let Some(Hit::Hover { label, .. }) = self.query(name, "hover", requests).unwrap() else {
            panic!("missing hover for {name}")
        };
        label
    }

    fn definition(&mut self, name: &str, requests: usize) -> Option<u32> {
        self.query(name, "definition", requests)
            .unwrap()
            .map(|hit| match hit {
                Hit::Definition { range, .. } => range.start.line,
                _ => panic!("expected definition"),
            })
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn checks_expire_only_conflicting_snapshots_before_watcher_delivery() {
    let mut p = Project::new("observations");
    p.open("a", MAIN);
    p.open("b", MAIN);
    p.open("c", GOOD);
    let dep = p.path("model");
    for path in ["a", "b", "c"] {
        assert!(p.hover(path, 1).contains("i32"));
    }
    assert_eq!(p.verify(false), Outcome::Complete);
    assert_eq!(p.definition("a", 0), Some(0));

    fs::write(&dep, BAD).unwrap();
    assert_eq!(p.verify(true), Outcome::Cancelled);
    fs::write(&dep, " ".repeat(4097)).unwrap();
    assert_eq!(
        p.verify(false),
        Outcome::Failed(zil_base::ResultCategory::ResourceLimit)
    );
    for path in ["a", "b"] {
        assert!(p.hover(path, 0).contains("i32"));
    }
    fs::write(&dep, BAD).unwrap();
    assert_eq!(p.verify(false), Outcome::Complete);
    for path in ["b", "a"] {
        let Some(Hit::Completion(result)) = p.query(path, "completion", 1).unwrap() else {
            panic!("missing completion for {path}")
        };
        assert!(
            result
                .list
                .items
                .iter()
                .any(|i| i.label == "read" && i.detail.as_ref().unwrap().contains("bool"))
        );
        assert!(p.hover(path, 0).contains("bool"));
        assert_eq!(p.definition(path, 0), Some(1));
    }
    fs::remove_file(&dep).unwrap();
    p.verify(false);
    for path in ["b", "a"] {
        assert_eq!(p.definition(path, 1), None);
    }
    fs::write(&dep, GOOD).unwrap();
    p.verify(false);
    for path in ["a", "b"] {
        assert_eq!(p.definition(path, 1), Some(0));
    }
    fs::write(&dep, format!("\n{GOOD}")).unwrap();
    p.verify(false);
    assert_eq!(p.definition("b", 1), Some(1));
    assert!(p.hover("c", 0).contains("i32"));
}

#[test]
fn a_newer_root_cannot_confirm_an_answer_from_a_conflicting_snapshot() {
    let mut p = Project::new("shared");
    for name in ["a", "b"] {
        p.open(name, &format!("import shared; {MAIN}"));
    }
    p.open("c", GOOD);
    p.open("shared", GOOD);
    assert!(p.hover("a", 1).contains("i32"));
    let stale_a = {
        let store = p.cache.shared.inner.lock().unwrap();
        Arc::clone(&store.entries.get(&p.path("a")).unwrap().snapshot)
    };
    fs::write(p.path("model"), BAD).unwrap();
    // Freshness checking detects the drifted disk dependency before reusing root `a`,
    // refreshing all roots consistently without serving any stale hit.
    assert!(p.hover("shared", 3).contains("i32"));
    assert!(p.hover("a", 0).contains("bool"));
    assert!(p.hover("shared", 0).contains("i32"));

    // Cross-root consistency guard must still reject combining an older snapshot of `a`
    // with a newer snapshot of `b` that observed a different `model.zil`.
    let fresh_b = {
        let store = p.cache.shared.inner.lock().unwrap();
        Arc::clone(&store.entries.get(&p.path("b")).unwrap().snapshot)
    };
    assert!(!snapshots_mutually_consistent(&[
        (p.path("a"), Arc::clone(&stale_a)),
        (p.path("b"), Arc::clone(&fresh_b)),
    ]));
    let mut mixed = BTreeMap::new();
    mixed.insert(
        p.path("a"),
        PublishedEntry {
            snapshot: stale_a,
            adopted: true,
        },
    );
    assert!(reconcile_shared_entries(
        &mut mixed,
        &p.path("b"),
        &fresh_b.sources,
        &fresh_b.probed_missing_paths,
    ));
    assert!(!mixed.contains_key(&p.path("a")));
}

#[test]
fn dual_dependency_drift_wins_over_other_file_fault_and_same_length_edit_detected() {
    const SAME_LEN: &str = "pub fn read() -> u32 { 1 }";
    assert_eq!(GOOD.len(), SAME_LEN.len());

    // 1. Both filename orders (`dep = alpha, aux = zeta` AND `dep = zeta, aux = alpha`)
    //    must let confirmed drift on `dep` win over `ResourceLimit` (and Unix `IoError`)
    //    on `aux`, while preserving single-fault held-handle behavior when `dep` is unchanged.
    for (dep_name, aux_name) in [("alpha", "zeta"), ("zeta", "alpha")] {
        let mut p = Project::new(&format!("dual-{dep_name}"));
        let main_src = format!(
            "import alpha; import zeta; pub fn main() -> i32 {{ let v = {dep_name}.read(); return {aux_name}.aux(); }}"
        );
        let aux_good = "pub fn aux() -> i32 { 0 }";
        fs::write(p.path(dep_name), GOOD).unwrap();
        fs::write(p.path(aux_name), aux_good).unwrap();
        p.open("a", &main_src);
        p.client.scheduler.entries = Some(Arc::new([p.path("a")].into()));
        assert_eq!(p.verify(false), Outcome::Complete);

        // Adopt snapshot and verify initial answer.
        assert!(p.hover("a", 1).contains("i32"));
        assert_eq!(p.definition("a", 0), Some(0));

        // Single fault on `aux` alone while `dep` is genuinely unchanged keeps held snapshot.
        fs::write(p.path(aux_name), " ".repeat(4097)).unwrap();
        assert!(p.hover("a", 0).contains("i32"));

        // Confirmed drift on `dep` while `aux` is oversized MUST win and reject stale data!
        fs::write(p.path(dep_name), BAD).unwrap();
        let err = p.query("a", "hover", 1).unwrap_err();
        assert_eq!(
            err.code as i32,
            ErrorCode::RequestFailed as i32,
            "dual limit fault ({dep_name}/{aux_name}) must not return stale hover"
        );
        // Retry must also fail cleanly (not return stale i32).
        assert_eq!(
            p.query("a", "hover", 1).unwrap_err().code as i32,
            ErrorCode::RequestFailed as i32
        );

        // Restore `aux`: fresh drift on `dep` is immediately visible.
        fs::write(p.path(aux_name), aux_good).unwrap();
        assert!(p.hover("a", 1).contains("bool"));
        assert_eq!(p.definition("a", 0), Some(1));

        // Reset to GOOD and also test Unix `chmod 0` I/O fault on `aux` (non-root only).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::write(p.path(dep_name), GOOD).unwrap();
            assert_eq!(p.verify(false), Outcome::Complete);
            assert!(p.hover("a", 1).contains("i32"));

            let aux_path = p.path(aux_name);
            let orig_mode = fs::metadata(&aux_path).unwrap().permissions().mode();
            let _ = fs::set_permissions(&aux_path, fs::Permissions::from_mode(0o000));
            // Only assert if the kernel enforces mode 000 (skip if running as root).
            let unreadable = fs::read_to_string(&aux_path).is_err();
            if unreadable {
                // Single IO fault with unchanged `dep` preserves held snapshot.
                assert!(p.hover("a", 0).contains("i32"));
                // Confirmed drift on `dep` MUST win over IO error on `aux`.
                fs::write(p.path(dep_name), BAD).unwrap();
                let io_err = p.query("a", "hover", 1).unwrap_err();
                assert_ne!(
                    io_err.code as i32,
                    ErrorCode::RequestCanceled as i32,
                    "dual io fault ({dep_name}/{aux_name}) must reject stale data"
                );
                // Restore `aux` permissions and confirm fresh bool/line 1.
                fs::set_permissions(&aux_path, fs::Permissions::from_mode(orig_mode)).unwrap();
                assert!(p.hover("a", 1).contains("bool"));
                assert_eq!(p.definition("a", 0), Some(1));
            } else {
                fs::set_permissions(&aux_path, fs::Permissions::from_mode(orig_mode)).unwrap();
            }
        }
    }

    // 2. Same-length edit must be detected BOTH within the 50ms racy window AND after
    //    non-racy stamp promotion.
    let mut p = Project::new("same-len-racy");
    p.open("a", MAIN);
    p.client.scheduler.entries = Some(Arc::new([p.path("a")].into()));
    assert_eq!(p.verify(false), Outcome::Complete);
    assert!(p.hover("a", 1).contains("i32"));

    // Rapid same-length edit (< 50ms)
    fs::write(p.path("model"), SAME_LEN).unwrap();
    assert!(p.hover("a", 1).contains("u32"));

    // Wait > 60ms so the clean stamp promotes to non-racy, then hot-query twice,
    // then apply another same-length edit and confirm immediate detection.
    std::thread::sleep(std::time::Duration::from_millis(65));
    assert!(p.hover("a", 0).contains("u32"));
    assert!(p.hover("a", 0).contains("u32"));
    fs::write(p.path("model"), GOOD).unwrap();
    assert!(p.hover("a", 1).contains("i32"));
}
