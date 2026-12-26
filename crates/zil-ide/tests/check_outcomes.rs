// Run all compiler contracts with cargo test -p zil-ide --test check_outcomes -- --include-ignored
use std::{fs, sync::Arc};
use zil_base::{FileId, ModuleId, Phase, ResultCategory::*, SourceUnit};
use zil_driver::{CompileOptions, ProjectManifest};
use zil_ide::{CheckKind::Verify, EditorSession, Outcome, Workspace};

const MAIN: &str = "main.zil";

fn updates() -> String {
    format!(
        "fn main() -> i32 {{ var x = 1; {} x }}",
        "x += 1;".repeat(128)
    )
}

#[test]
fn sufficient_budget_accepts_updates_and_rejects_a_real_loan_conflict() {
    let mut session = EditorSession::new();
    let mut ws = Workspace::default();
    ws.open(MAIN, 1, updates()).unwrap();
    let valid = ws.request(MAIN, Verify).unwrap().run(&mut session);
    assert_eq!(ws.finish(&valid), Outcome::Complete);
    assert_eq!(valid.report().compiler().verification_runs, 1);
    ws.close(MAIN).unwrap();
    ws.open(
        MAIN,
        1,
        "fn main() -> i32 { var x = 10; let p = x^; x = 11; p.* }",
    )
    .unwrap();
    let invalid = ws.request(MAIN, Verify).unwrap().run(&mut session);
    let report = invalid.report().compiler();
    assert_eq!(report.status, SafeReject);
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.code == "E-SAFETY-SOLVE")
    );
    assert!(matches!(
        ws.finish(&invalid),
        Outcome::Complete | Outcome::Partial
    ));
}

#[test]
#[ignore = "driver still classifies solver budget exhaustion as a safety violation"]
fn solver_limit_is_an_incomplete_check_on_cold_and_resident_paths() {
    let text = updates();
    let src = SourceUnit::new(FileId(0), ModuleId(0), MAIN, text.as_str());
    let mut options = CompileOptions::default();
    options.limits.max_analysis_steps = 80;
    let cold = zil_driver::compile_source(&src, &options);
    let mut ws = Workspace::default();
    ws.configure(options);
    ws.open(MAIN, 1, text).unwrap();
    let mut session = EditorSession::new();
    for _ in 0..2 {
        let response = ws.request(MAIN, Verify).unwrap().run(&mut session);
        assert_eq!(
            (
                cold.status,
                response.report().compiler().status,
                ws.finish(&response)
            ),
            (ResourceLimit, ResourceLimit, Outcome::Failed(ResourceLimit))
        );
        ws.publish(|p| panic!("failed solve published {p:?}"));
    }
}

#[test]
fn cancelled_and_limited_rechecks_preserve_visible_errors_until_recovery() {
    let root = std::env::temp_dir().join(format!("zil-limit-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let entry = root.join(MAIN);
    let model = root.join("model.zil");
    let text = "import model; fn main() -> i32 { model.read() }";
    fs::write(root.join("Zil.toml"), "[package]\nroot = \"main.zil\"\n").unwrap();
    fs::write(&entry, text).unwrap();
    fs::write(&model, "pub fn read() -> bool { true }").unwrap();
    let mut opts = CompileOptions::default();
    opts.limits.max_tokens = 32;
    opts.project = Some(Arc::new(
        ProjectManifest::open(&root, &opts.limits).unwrap(),
    ));
    let mut ws = Workspace::default();
    ws.configure(opts);
    let path = entry.to_str().unwrap();
    ws.open(path, 1, text).unwrap();
    let mut session = EditorSession::new();
    let first = ws.request(path, Verify).unwrap().run(&mut session);
    assert_eq!(ws.finish(&first), Outcome::Complete);
    let mut sent = vec![];
    ws.publish(|p| sent.push(p));
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].diagnostics[0].raw.code, "E-TYPE-MISMATCH");

    // Only the disk input changes. No watcher or configuration event withdraws the old list.
    fs::write(
        &model,
        format!("pub fn read() -> i32 {{ {} 0 }}", "let n = 1;".repeat(12)),
    )
    .unwrap();
    let cancelled = ws.request(path, Verify).unwrap();
    cancelled.cancellation().cancel();
    assert_eq!(ws.finish(&cancelled.run(&mut session)), Outcome::Cancelled);
    ws.publish(|p| panic!("cancellation published {p:?}"));
    let limited = ws.request(path, Verify).unwrap().run(&mut session);
    assert_eq!(ws.finish(&limited), Outcome::Failed(ResourceLimit));
    ws.publish(|p| panic!("failed retry published {p:?}"));

    fs::write(&model, "pub fn read() -> i32 { 7 }").unwrap();
    let fixed = ws.request(path, Verify).unwrap().run(&mut session);
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(ws.finish(&fixed), Outcome::Complete);
    assert_eq!(fixed.report().compiler().verification_runs, 1);
    ws.publish(|p| sent.push(p));
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1].path, path);
    assert!(sent[1].diagnostics.is_empty());
}

fn cancel_after_parse(stop: usize) {
    let src = SourceUnit::new(
        FileId(0),
        ModuleId(0),
        MAIN,
        "import std.cmp; fn main() -> i32 { 7 }",
    );
    let mut session = EditorSession::new();
    for _ in 0..2 {
        let options = CompileOptions::default();
        let mut parses = 0;
        let stopped = session.analyze_with_observer(&src, &options, &mut |ev| {
            if ev.phase == Phase::Parse {
                parses += 1;
                if parses == stop {
                    options.cancellation.cancel();
                }
            }
        });
        assert!(options.cancellation.is_cancelled());
        assert_eq!(stopped.status, Cancelled);
        let recovered = session.analyze(&src, &CompileOptions::default());
        assert_eq!(
            (recovered.status, recovered.verification_runs),
            (Success, 1)
        );
        assert_eq!(
            (stopped.verification_attempts, stopped.verification_runs),
            (0, 0)
        );
    }
}

#[test]
fn cancelling_at_entry_parse_skips_verify_and_allows_a_clean_retry() {
    cancel_after_parse(1);
}

#[test]
#[ignore = "driver still enters verification when cancelled while parsing a dependency"]
fn cancelling_at_dependency_parse_skips_verify_and_allows_a_clean_retry() {
    cancel_after_parse(2);
}
