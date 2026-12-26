use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use zil_base::{FileId, Phase, ResultCategory};
use zil_driver::{
    CancellationToken, CompilationSession, CompileOptions, DiagnosticCoverage, DiagnosticOutcome,
    FsInputView, InputFileState, InputView, OverlayEntry, OverlayInputView, SourceOrigin, Stage,
    normalize_input_path,
};

fn unique_temp_dir(prefix: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("{prefix}_{}_{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn c3_unsaved_dependency_four_step_cycle_matches_cold_disk_and_never_writes_disk() {
    let dir = unique_temp_dir("zil_c3_four_step");
    let main_path = dir.join("main.zil");
    let model_path = dir.join("model.zil");

    let main_src = "import model;\npub fn main() -> i32 { return model.value(); }\n";
    let model_disk = "pub fn value() -> i32 { return 7; }\n";
    fs::write(&main_path, main_src).expect("write main.zil");
    fs::write(&model_path, model_disk).expect("write model.zil");

    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };

    // Step 1: model.zil returns i32 cleanly -> Success, FullReplacement, 0 diagnostics.
    let v1 = OverlayInputView::with_disk_fallback(
        1,
        [(model_path.clone(), OverlayEntry::text(model_disk, Some(1)))],
    );
    let r1 = session.diagnose(&main_path, &v1, &opts);
    assert_eq!(r1.revision, 1);
    assert_eq!(r1.outcome, DiagnosticOutcome::Success);
    assert_eq!(r1.coverage, DiagnosticCoverage::FullReplacement);
    assert!(r1.diagnostics().is_empty());
    assert_eq!(r1.report.verification_runs, 1);
    assert_eq!(r1.sources.len(), 2);
    assert_eq!(r1.source(FileId(0)).unwrap().origin, SourceOrigin::Disk);
    assert_eq!(r1.source(FileId(1)).unwrap().origin, SourceOrigin::Overlay);
    assert_eq!(r1.source(FileId(1)).unwrap().version, Some(1));

    // Step 2: model.zil changes in memory to return bool (valid module, breaks main.zil).
    let model_bool = "pub fn value() -> bool { return true; }\n";
    let v2 = OverlayInputView::with_disk_fallback(
        2,
        [(model_path.clone(), OverlayEntry::text(model_bool, Some(2)))],
    );
    let r2 = session.diagnose(&main_path, &v2, &opts);
    assert_eq!(r2.revision, 2);
    assert_eq!(r2.outcome, DiagnosticOutcome::SemanticReject);
    assert_eq!(r2.coverage, DiagnosticCoverage::FullReplacement);
    assert!(!r2.diagnostics().is_empty());
    let d2 = &r2.diagnostics()[0];
    let f2 = d2.span.expect("main.zil diagnostic must have span").file;
    assert_eq!(
        r2.source(f2).unwrap().path,
        normalize_input_path(&main_path),
        "error must point to main.zil when model.value() returns bool"
    );
    // Both entry and overlaid model.zil remain indexed even on failure.
    assert_eq!(r2.sources.len(), 2);
    assert_eq!(r2.source(FileId(1)).unwrap().text.as_ref(), model_bool);

    // Step 3: model.zil declares i32 but returns bool -> error moves to model.zil.
    let model_broken = "pub fn value() -> i32 { return true; }\n";
    let v3 = OverlayInputView::with_disk_fallback(
        3,
        [(
            model_path.clone(),
            OverlayEntry::text(model_broken, Some(3)),
        )],
    );
    let r3 = session.diagnose(&main_path, &v3, &opts);
    assert_eq!(r3.revision, 3);
    assert_eq!(r3.outcome, DiagnosticOutcome::SemanticReject);
    assert_eq!(r3.coverage, DiagnosticCoverage::FullReplacement);
    let d3 = &r3.diagnostics()[0];
    let f3 = d3.span.expect("model.zil diagnostic must have span").file;
    assert_eq!(
        r3.source(f3).unwrap().path,
        normalize_input_path(&model_path),
        "error must point to model.zil"
    );
    assert_eq!(r3.source(f3).unwrap().text.as_ref(), model_broken);

    // Step 4: model.zil restored to valid i32 -> Success, 0 diagnostics, fresh verification.
    let v4 = OverlayInputView::with_disk_fallback(
        4,
        [(model_path.clone(), OverlayEntry::text(model_disk, Some(4)))],
    );
    let r4 = session.diagnose(&main_path, &v4, &opts);
    assert_eq!(r4.outcome, DiagnosticOutcome::Success);
    assert_eq!(r4.coverage, DiagnosticCoverage::FullReplacement);
    assert!(r4.diagnostics().is_empty());
    assert_eq!(r4.report.verification_runs, 1);

    // Disk was NEVER modified by any overlay edit!
    assert_eq!(fs::read_to_string(&model_path).unwrap(), model_disk);

    // Cold disk parity check on Step 1/4 state.
    let cold = CompilationSession::new().diagnose(&main_path, &FsInputView, &opts);
    assert_eq!(cold.outcome, r4.outcome);
    assert_eq!(cold.diagnostics(), r4.diagnostics());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn c3_missing_candidate_appearance_deletion_masking_and_disk_restore() {
    let dir = unique_temp_dir("zil_c3_missing_delete");
    let main_path = dir.join("main.zil");
    let helper_path = dir.join("helper.zil");
    let sub_mod_path = dir.join("sub").join("mod.zil");

    let main_src =
        "import helper;\nimport sub;\npub fn main() -> i32 { return helper.a() + sub.b(); }\n";
    fs::write(&main_path, main_src).expect("write main.zil");
    // Only helper.zil exists on disk initially; sub/mod.zil does NOT exist on disk!
    fs::write(&helper_path, "pub fn a() -> i32 { return 10; }\n").expect("write helper.zil");

    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };

    // 1. `sub` missing -> fails cleanly and records probed missing candidates (`sub.zil`, `sub/mod.zil`).
    let v1 = OverlayInputView::with_disk_fallback(1, []);
    let r1 = session.diagnose(&main_path, &v1, &opts);
    assert_eq!(r1.outcome, DiagnosticOutcome::SemanticReject);
    assert!(
        r1.probed_missing_paths
            .contains(&normalize_input_path(&dir.join("sub.zil"))),
        "missing candidate sub.zil must be recorded: {:?}",
        r1.probed_missing_paths
    );
    assert!(
        r1.probed_missing_paths
            .contains(&normalize_input_path(&sub_mod_path)),
        "missing candidate sub/mod.zil must be recorded: {:?}",
        r1.probed_missing_paths
    );

    // 2. Previously-missing `sub/mod.zil` appears ONLY in memory (virtual directory `sub/`!) -> Success!
    let v2 = OverlayInputView::with_disk_fallback(
        2,
        [(
            sub_mod_path.clone(),
            OverlayEntry::text("pub fn b() -> i32 { return 32; }\n", Some(1)),
        )],
    );
    assert!(v2.is_dir(&dir.join("sub")));
    assert_eq!(v2.file_state(&sub_mod_path), InputFileState::Overlay);
    let r2 = session.diagnose(&main_path, &v2, &opts);
    assert_eq!(
        r2.outcome,
        DiagnosticOutcome::Success,
        "{:?}",
        r2.diagnostics()
    );
    assert_eq!(r2.coverage, DiagnosticCoverage::FullReplacement);
    assert_eq!(r2.report.verification_runs, 1);
    assert_eq!(r2.sources.len(), 3);

    // 3. Mask existing disk file `helper.zil` via `OverlayEntry::Deleted` -> SemanticReject!
    let v3 = OverlayInputView::with_disk_fallback(
        3,
        [
            (helper_path.clone(), OverlayEntry::Deleted),
            (
                sub_mod_path.clone(),
                OverlayEntry::text("pub fn b() -> i32 { return 32; }\n", Some(1)),
            ),
        ],
    );
    assert_eq!(v3.file_state(&helper_path), InputFileState::Missing);
    let r3 = session.diagnose(&main_path, &v3, &opts);
    assert_eq!(r3.outcome, DiagnosticOutcome::SemanticReject);
    assert!(
        r3.probed_missing_paths
            .contains(&normalize_input_path(&helper_path))
    );

    // 4. Close overlay on `helper.zil` (falls back to disk) while keeping `sub/mod.zil` -> Success again!
    let r4 = session.diagnose(&main_path, &v2, &opts);
    assert_eq!(r4.outcome, DiagnosticOutcome::Success);
    assert_eq!(r4.report.verification_runs, 1);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn c3_pure_memory_unicode_spans_and_non_committable_outcomes() {
    let root = PathBuf::from("/virtual/c3_unicode_proj");
    let main_path = root.join("main.zil");
    let dep_path = root.join("dep.zil");

    let main_src = "// 中文🧪注释\nimport dep;\npub fn main() -> i32 { return dep.bad(); }\n";
    let dep_src = "// 表情🚀\npub fn bad() -> i32 { return true; }\n";

    let view = OverlayInputView::memory_only(
        10,
        [
            (main_path.clone(), OverlayEntry::text(main_src, Some(1))),
            (dep_path.clone(), OverlayEntry::text(dep_src, Some(2))),
        ],
    );
    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };

    // Pure in-memory UTF-8/emoji cross-file diagnosis: failure still returns exact SourceIdentity text.
    let rep = session.diagnose(&main_path, &view, &opts);
    assert_eq!(rep.outcome, DiagnosticOutcome::SemanticReject);
    assert_eq!(rep.coverage, DiagnosticCoverage::FullReplacement);
    assert!(rep.is_committable());
    let d = &rep.diagnostics()[0];
    let sp = d.span.expect("span present");
    let src_id = rep.source(sp.file).expect("source indexed");
    assert_eq!(src_id.path, normalize_input_path(&dep_path));
    assert_eq!(src_id.text.as_ref(), dep_src);
    assert!(sp.start <= sp.end && sp.end <= src_id.text.len());
    assert!(src_id.text.is_char_boundary(sp.start) && src_id.text.is_char_boundary(sp.end));

    // Cancelled -> NonCommittable, outcome=Cancelled.
    let cancel = CancellationToken::new();
    cancel.cancel();
    let cancel_opts = CompileOptions {
        stop_after: Stage::Verify,
        cancellation: cancel,
        ..CompileOptions::default()
    };
    let r_cancel = session.diagnose(&main_path, &view, &cancel_opts);
    assert_eq!(r_cancel.outcome, DiagnosticOutcome::Cancelled);
    assert_eq!(r_cancel.coverage, DiagnosticCoverage::NonCommittable);
    assert!(!r_cancel.is_committable());
    assert_eq!(r_cancel.report.status, ResultCategory::Cancelled);

    // ResourceLimit -> NonCommittable, outcome=ResourceLimit.
    let mut limit_opts = opts.clone();
    limit_opts.limits.max_source_bytes = 8;
    let r_lim = session.diagnose(&main_path, &view, &limit_opts);
    assert_eq!(r_lim.outcome, DiagnosticOutcome::ResourceLimit);
    assert_eq!(r_lim.coverage, DiagnosticCoverage::NonCommittable);
    assert!(!r_lim.is_committable());
    assert_eq!(r_lim.report.status, ResultCategory::ResourceLimit);

    // Stage::Parse -> PartialReplacement (does not replace full verify scope).
    let parse_opts = CompileOptions {
        stop_after: Stage::Parse,
        ..CompileOptions::default()
    };
    let r_parse = session.diagnose(&main_path, &view, &parse_opts);
    assert_eq!(r_parse.outcome, DiagnosticOutcome::Success);
    assert_eq!(r_parse.coverage, DiagnosticCoverage::PartialReplacement);
    assert_eq!(r_parse.report.phase, Phase::Parse);
}

#[test]
fn c3_multi_entry_shared_error_and_overlaid_manifest() {
    let dir = unique_temp_dir("zil_c3_multi_entry");
    let src_dir = dir.join("src");
    let pkg_dir = dir.join("pkg").join("src");
    fs::create_dir_all(&src_dir).expect("create src");
    fs::create_dir_all(&pkg_dir).expect("create pkg/src");

    let entry_a = src_dir.join("entry_a.zil");
    let entry_b = src_dir.join("entry_b.zil");
    let shared = src_dir.join("shared.zil");
    let pkg_entry = pkg_dir.join("lib.zil");

    fs::write(
        &entry_a,
        "import shared;\npub fn main() -> i32 { return shared.compute(); }\n",
    )
    .expect("write entry_a");
    fs::write(
        &entry_b,
        "import shared;\npub fn main() -> i32 { return shared.compute() + 1; }\n",
    )
    .expect("write entry_b");
    fs::write(&shared, "pub fn compute() -> i32 { return 41; }\n").expect("write shared");

    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };

    // Both entries share an unsaved broken `shared.zil` -> both report diagnostics pointing to `shared.zil`.
    let broken_shared = "pub fn compute() -> i32 { return false; }\n";
    let v_broken = OverlayInputView::with_disk_fallback(
        1,
        [(shared.clone(), OverlayEntry::text(broken_shared, Some(1)))],
    );
    let ra = session.diagnose(&entry_a, &v_broken, &opts);
    let rb = session.diagnose(&entry_b, &v_broken, &opts);
    assert_eq!(ra.outcome, DiagnosticOutcome::SemanticReject);
    assert_eq!(rb.outcome, DiagnosticOutcome::SemanticReject);
    let fa = ra.diagnostics()[0].span.expect("span a").file;
    let fb = rb.diagnostics()[0].span.expect("span b").file;
    assert_eq!(ra.source(fa).unwrap().path, normalize_input_path(&shared));
    assert_eq!(rb.source(fb).unwrap().path, normalize_input_path(&shared));

    // Project manifest (`Zil.toml`) with dependency package + overlaid root & virtual root submodule.
    let manifest_path = dir.join("Zil.toml");
    let pkg_manifest_path = dir.join("pkg").join("Zil.toml");
    let root_manifest =
        "[package]\nroot = \"src/entry_a.zil\"\n\n[dependencies]\nmylib = { path = \"pkg\" }\n";
    let pkg_manifest = "[package]\nroot = \"src/lib.zil\"\n";
    let pkg_src = "pub fn answer() -> i32 { return 42; }\n";
    fs::write(&manifest_path, root_manifest).expect("write root Zil.toml");
    fs::write(&pkg_manifest_path, pkg_manifest).expect("write pkg Zil.toml");
    fs::write(&pkg_entry, pkg_src).expect("write pkg lib.zil");

    let manifest =
        zil_driver::ProjectManifest::open(&manifest_path, &opts.limits).expect("open Zil.toml");
    let manifest_opts = CompileOptions {
        stop_after: Stage::Verify,
        project: Some(std::sync::Arc::new(manifest)),
        ..CompileOptions::default()
    };
    let entry_using_pkg = "import mylib;\nimport extra;\npub fn main() -> i32 { return mylib.answer() + extra.delta(); }\n";
    let virtual_extra = dir.join("extra.zil");
    let v_manifest = OverlayInputView::with_disk_fallback(
        2,
        [
            (
                entry_a.clone(),
                OverlayEntry::text(entry_using_pkg, Some(1)),
            ),
            (
                virtual_extra.clone(),
                OverlayEntry::text("pub fn delta() -> i32 { return 8; }\n", Some(1)),
            ),
        ],
    );
    let r_pkg = session.diagnose(&entry_a, &v_manifest, &manifest_opts);
    assert_eq!(
        r_pkg.outcome,
        DiagnosticOutcome::Success,
        "{:?}",
        r_pkg.diagnostics()
    );
    assert_eq!(r_pkg.report.verification_runs, 1);
    assert!(r_pkg.sources.values().any(
        |s| s.path == normalize_input_path(&virtual_extra) && s.origin == SourceOrigin::Overlay
    ));
    assert!(
        r_pkg
            .sources
            .values()
            .any(|s| s.path == normalize_input_path(&pkg_entry) && s.origin == SourceOrigin::Disk)
    );

    let _ = fs::remove_dir_all(&dir);
}
