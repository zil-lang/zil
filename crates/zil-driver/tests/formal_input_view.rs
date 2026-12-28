#![cfg(feature = "formal")]
#![forbid(unsafe_code)]
//! Integration tests for unified `InputView`-backed formal verification (`prove_with_input`):
//! - Multi-module unsaved `.zil` and `.zilp` sidecars read exclusively through `InputView`
//! - Exact `clause_span` (`.zilp`) and `program_point_span` (`.zil`) source mapping
//! - `.zilp` deletion tombstones (`OverlayEntry::Deleted`)
//! - Cooperative cancellation returning `ResultCategory::Cancelled` without cache pollution
//! - Honest `BoundedPass` and `ToolUnavailable`/`Incomplete` verdict reporting

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use zil_base::ResultCategory;
use zil_driver::{
    CancellationToken, CompilationSession, ObligationStatus, OverlayEntry, OverlayInputView,
    ProveCliOptions, ProveVerdict, SmtSolver, VerificationLevel,
};

static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let id = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "zil-driver-formal-input-view-{tag}-{}-{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn z3_prove_opts() -> ProveCliOptions {
    let mut opts = ProveCliOptions::default();
    opts.prove.level = VerificationLevel::Smt;
    opts.prove.solver = SmtSolver::Z3;
    opts.prove.strict = false;
    opts
}

#[test]
fn prove_with_input_reads_unsaved_multi_module_zil_and_zilp_with_exact_spans() {
    let dir = temp_dir("unsaved-multi");
    let main_path = dir.join("main.zil");
    let math_path = dir.join("math.zil");
    let math_zilp = dir.join("math.zilp");

    // Deliberately write NOTHING to disk: everything comes from memory-only OverlayInputView.
    let main_src = r#"import math;

pub fn main() -> i32 {
    let v = math.inc_pos(5);
    if v == 6 {
        return 0;
    }
    return 1;
}
"#;
    let math_src = r#"pub fn inc_pos(x: i64) -> i64 {
    return x + 1;
}
"#;
    let bad_zilp = r#"#spec inc_pos {
    requires 0 <= x && x < 100
    no_trap
    ensures result == x + 2
}
"#;

    let overlay_bad = OverlayInputView::memory_only(
        1,
        [
            (
                main_path.clone(),
                OverlayEntry::text(Arc::from(main_src), Some(1)),
            ),
            (
                math_path.clone(),
                OverlayEntry::text(Arc::from(math_src), Some(1)),
            ),
            (
                math_zilp.clone(),
                OverlayEntry::text(Arc::from(bad_zilp), Some(1)),
            ),
        ],
    );

    let mut session = CompilationSession::new();
    let opts = z3_prove_opts();
    let bad_report = session.prove_with_input(&main_path, &overlay_bad, &opts);
    assert_eq!(
        bad_report.verdict(),
        Some(ProveVerdict::Failed),
        "expected unsaved failing .zilp postcondition to fail, got status={:?} diags={:?}",
        bad_report.status,
        bad_report.diagnostics
    );
    assert!(
        bad_report.sidecar_files.iter().any(|p| p == &math_zilp),
        "expected math.zilp in sidecar_files, got {:?}",
        bad_report.sidecar_files
    );
    assert!(bad_report.prover_calls > 0);
    assert!(bad_report.external_solver_invocations > 0);

    let proved = bad_report.proved.as_ref().expect("proved report");
    assert!(!proved.trust_ledger.failures.is_empty());
    let failure = &proved.trust_ledger.failures[0];
    assert!(
        failure.counterexample.is_some(),
        "expected concrete counterexample on failing postcondition: {failure:?}"
    );
    let clause_span = proved
        .trust_ledger
        .clause_span(&failure.obligation)
        .expect("clause_span for failing obligation");
    let clause_src = bad_report
        .sources
        .get(&clause_span.file)
        .expect("clause source identity in ProveReport.sources");
    assert_eq!(
        clause_src.path, math_zilp,
        "clause_span should point into unsaved math.zilp"
    );
    let program_span = proved
        .trust_ledger
        .program_point_span(&failure.obligation)
        .expect("program_point_span for failing obligation");
    let program_src = bad_report
        .sources
        .get(&program_span.file)
        .expect("program source identity in ProveReport.sources");
    assert_eq!(
        program_src.path, math_path,
        "program_point_span should point into unsaved math.zil"
    );

    // Fix ONLY the unsaved `.zilp` buffer and re-prove in the same session.
    let good_zilp = r#"#spec inc_pos {
    requires 0 <= x && x < 100
    no_trap
    ensures result == x + 1 && result > 0
}
"#;
    let overlay_good = OverlayInputView::memory_only(
        2,
        [
            (
                main_path.clone(),
                OverlayEntry::text(Arc::from(main_src), Some(1)),
            ),
            (
                math_path.clone(),
                OverlayEntry::text(Arc::from(math_src), Some(1)),
            ),
            (
                math_zilp.clone(),
                OverlayEntry::text(Arc::from(good_zilp), Some(2)),
            ),
        ],
    );
    let good_report = session.prove_with_input(&main_path, &overlay_good, &opts);
    assert_eq!(
        good_report.verdict(),
        Some(ProveVerdict::Proved),
        "expected fixed unsaved .zilp to prove cleanly, got {:?}",
        good_report
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.failures)
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn prove_with_input_honors_deleted_zilp_tombstone() {
    let dir = temp_dir("deleted-zilp");
    let main_path = dir.join("main.zil");
    let main_zilp = dir.join("main.zilp");

    let main_src = r#"pub fn add_one(x: i64) -> i64 {
    return x + 1;
}
pub fn main() -> i32 {
    if add_one(2) == 3 { return 0; }
    return 1;
}
"#;
    let failing_disk_zilp = r#"#spec add_one {
    requires 0 <= x && x < 100
    ensures result == x + 99
}
"#;
    fs::write(&main_path, main_src).expect("write main.zil");
    fs::write(&main_zilp, failing_disk_zilp).expect("write failing disk main.zilp");

    // Overlay marks main.zilp as Deleted -> must NOT read failing disk sidecar.
    let overlay =
        OverlayInputView::with_disk_fallback(1, [(main_zilp.clone(), OverlayEntry::Deleted)]);
    let mut session = CompilationSession::new();
    let opts = z3_prove_opts();
    let report = session.prove_with_input(&main_path, &overlay, &opts);
    assert_eq!(report.verdict(), Some(ProveVerdict::Proved));
    assert!(
        report.sidecar_files.is_empty(),
        "deleted .zilp tombstone must suppress disk sidecar, got {:?}",
        report.sidecar_files
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn prove_with_input_cancellation_does_not_pollute_session_cache() {
    let dir = temp_dir("cancel");
    let main_path = dir.join("main.zil");
    let main_src = r#"pub fn dbl(x: i64) -> i64 {
    return x + x;
}
#spec dbl {
    requires 0 <= x && x < 100
    no_trap
    ensures result == x * 2
}
pub fn main() -> i32 {
    if dbl(3) == 6 { return 0; }
    return 1;
}
"#;
    let overlay = OverlayInputView::memory_only(
        1,
        [(
            main_path.clone(),
            OverlayEntry::text(Arc::from(main_src), Some(1)),
        )],
    );

    let mut session = CompilationSession::new();

    // 1. Pre-cancelled at compile/frontend layer.
    let cancel_token = CancellationToken::new();
    cancel_token.cancel();
    let mut opts_cancelled = z3_prove_opts();
    opts_cancelled.compile.cancellation = cancel_token.clone();
    opts_cancelled.prove.cancel = Some(cancel_token);
    let rep_cancelled = session.prove_with_input(&main_path, &overlay, &opts_cancelled);
    assert_eq!(rep_cancelled.status, ResultCategory::Cancelled);
    assert_eq!(rep_cancelled.prover_calls, 0);
    assert_eq!(rep_cancelled.external_solver_invocations, 0);

    // 2. Cancelled via `prove.cancel` token (exits before solver work without cache pollution).
    let prove_cancel = CancellationToken::new();
    prove_cancel.cancel();
    let mut opts_l2_cancel = z3_prove_opts();
    opts_l2_cancel.prove.cancel = Some(prove_cancel);
    let rep_l2 = session.prove_with_input(&main_path, &overlay, &opts_l2_cancel);
    assert_eq!(rep_l2.status, ResultCategory::Cancelled);
    assert!(matches!(
        rep_l2.verdict(),
        None | Some(ProveVerdict::Cancelled)
    ));
    assert_eq!(rep_l2.external_solver_invocations, 0);

    // 3. Subsequent normal prove in the same session still succeeds cleanly.
    let rep_ok = session.prove_with_input(&main_path, &overlay, &z3_prove_opts());
    assert_eq!(rep_ok.status, ResultCategory::Success);
    assert_eq!(rep_ok.verdict(), Some(ProveVerdict::Proved));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn prove_with_input_reports_honest_bounded_and_tool_unavailable_verdicts() {
    let dir = temp_dir("honest-verdicts");
    let main_path = dir.join("main.zil");
    let main_src = r#"pub fn add_one(x: i64) -> i64 {
    return x + 1;
}
#spec add_one {
    requires 0 <= x && x < 100
    no_trap
    ensures result == x + 1
}
#lemma add_zero(a: i64) {
    ensures a + 0 == a
    #proof { smt }
}
pub fn main() -> i32 {
    if add_one(1) == 2 { return 0; }
    return 1;
}
"#;
    let overlay = OverlayInputView::memory_only(
        1,
        [(
            main_path.clone(),
            OverlayEntry::text(Arc::from(main_src), Some(1)),
        )],
    );
    let mut session = CompilationSession::new();

    // L1 Bounded must report BoundedPass, NEVER Proved.
    let mut bounded_opts = ProveCliOptions::default();
    bounded_opts.prove.level = VerificationLevel::Bounded;
    let bounded_rep = session.prove_with_input(&main_path, &overlay, &bounded_opts);
    assert_eq!(bounded_rep.verdict(), Some(ProveVerdict::BoundedPass));

    // L4 Lean with non-existent lean binary must report Incomplete + ToolUnavailable.
    let mut missing_lean_opts = z3_prove_opts();
    missing_lean_opts.prove.level = VerificationLevel::Lean;
    missing_lean_opts.prove.lean_bin_override = Some(dir.join("definitely-missing-lean-bin"));
    missing_lean_opts.prove.export_lean_dir = Some(dir.join("lean-out"));
    let lean_rep = session.prove_with_input(&main_path, &overlay, &missing_lean_opts);
    assert_eq!(lean_rep.verdict(), Some(ProveVerdict::Incomplete));
    let ledger = &lean_rep.proved.as_ref().expect("proved").trust_ledger;
    assert!(
        ledger
            .obligations
            .iter()
            .any(|o| o.status == ObligationStatus::ToolUnavailable),
        "expected ToolUnavailable obligation, got {:?}",
        ledger.obligations
    );

    let _ = fs::remove_dir_all(&dir);
}
