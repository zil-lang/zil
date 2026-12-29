#![cfg(feature = "formal")]
#![forbid(unsafe_code)]
//! Integration tests for Track F Wave F-B3:
//! - Item 17 / §7.4 Release Required-Set Reconciliation `B ⊆ C`
//! - §7.3 Public Commitment Compatibility Checks
//! - Baseline Immutability Guards (rejecting pending branches that delete or weaken `B`)
//! - Unified `InputView`-backed `prove_input_view` (overlays, unopened `.zilp`, deleted `.zilp`,
//!   and cooperative `CancellationToken`).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use zil_base::ResultCategory;
use zil_driver::{
    BlockVisibility, CancellationToken, CandidateEvidence, CandidateReleaseView,
    CompatJustification, CompatVerdict, CompilationSession, CompileOptions, ObligationStatus,
    OverlayEntry, OverlayInputView, ProofPolicy, ProveCliOptions, ProveVerdict,
    PublicContractSummary, RELEASE_BASELINE_SCHEMA_VERSION, ReleaseBaseline, ReleaseViolationKind,
    RequiredObligation, SmtSolver, Stage, VerificationLevel, check_public_compatibility,
    prove_input_view, prove_input_view_report, prove_path, reconcile_release_set,
    reconcile_release_set_with_reviewed_baseline, render_prove_cli_json, verify_baseline_unchanged,
};

static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let id = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "zil-formal-release-{tag}-{}-{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dir");
    }
    fs::write(path, content).expect("write file");
}

fn make_req(id: &str, target: &str, pw: u32, min_policy: ProofPolicy) -> RequiredObligation {
    RequiredObligation {
        id: id.to_owned(),
        target: target.to_owned(),
        block_visibility: BlockVisibility::Public,
        target_visibility: BlockVisibility::Public,
        proposition_fp: format!("prop_fp::{id}"),
        precondition_fp: format!("pre_fp::{id}"),
        target_pointer_width: pw,
        min_policy,
        allowed_assumptions: BTreeSet::new(),
        require_non_vacuous: true,
        contract_deps_fp: None,
        public_contract: None,
    }
}

fn make_cand(
    id: &str,
    target: &str,
    pw: u32,
    achieved_policy: ProofPolicy,
    status: ObligationStatus,
) -> CandidateEvidence {
    CandidateEvidence {
        id: id.to_owned(),
        target: target.to_owned(),
        block_visibility: BlockVisibility::Public,
        target_visibility: BlockVisibility::Public,
        proposition_fp: format!("prop_fp::{id}"),
        precondition_fp: format!("pre_fp::{id}"),
        target_pointer_width: pw,
        achieved_policy,
        used_assumptions: BTreeSet::new(),
        freshly_verified_or_replayed: true,
        dependency_closure_valid: true,
        vacuity_checked: true,
        status,
        has_proof_evidence: true,
        contract_deps_fp: None,
        public_contract: None,
        compat_proof: None,
    }
}

fn base_contract(target: &str, requires: &[&str], ensures: &[&str]) -> PublicContractSummary {
    PublicContractSummary {
        target: target.to_owned(),
        target_visibility: BlockVisibility::Public,
        signature_fp: format!("sig::{target}::i64->i64"),
        requires_clauses: requires.iter().map(|s| (*s).to_owned()).collect(),
        ensures_clauses: ensures.iter().map(|s| (*s).to_owned()).collect(),
        env_requires: BTreeSet::new(),
        writes: BTreeSet::new(),
        exits: BTreeSet::new(),
        min_policy: ProofPolicy::StrictHybrid,
        assumptions: BTreeSet::new(),
        model_domain_fp: "model_fp_v1".to_owned(),
        quantifier_shape_fp: "quant_fp_v1".to_owned(),
    }
}

// ============================================================================
// Item 17: Release Required-Set Reconciliation `B ⊆ C`
// ============================================================================

#[test]
fn item17_release_reconciliation_exhaustive_fail_closed_matrix() {
    let baseline = ReleaseBaseline {
        schema_version: RELEASE_BASELINE_SCHEMA_VERSION,
        binding_encoding_version: ReleaseBaseline::CURRENT_BINDING_ENCODING_VERSION,
        baseline_id: "release-v3-2026".to_owned(),
        baseline_sha256: None,
        required_obligations: vec![
            make_req("spec::A::ensures[0]", "A", 64, ProofPolicy::StrictHybrid),
            make_req("spec::B::ensures[0]", "B", 64, ProofPolicy::StrictHybrid),
        ],
    }
    .with_integrity_hash();

    let ev_a = make_cand(
        "spec::A::ensures[0]",
        "A",
        64,
        ProofPolicy::StrictHybrid,
        ObligationStatus::ProvedAlethe,
    );
    let ev_b = make_cand(
        "spec::B::ensures[0]",
        "B",
        64,
        ProofPolicy::StrictHybrid,
        ObligationStatus::ProvedAlethe,
    );

    // 1. Selecting only A -> A remains locally Proved, release gate BLOCKED (MissingRequired B).
    let only_a = CandidateReleaseView {
        module_name: "svc".to_owned(),
        local_verdict: ProveVerdict::Proved,
        entries: vec![ev_a.clone()],
    };
    let r1 = reconcile_release_set(&baseline, &only_a, true);
    assert!(!r1.authorized, "missing B must block release");
    assert_eq!(
        r1.local_verdict,
        ProveVerdict::Proved,
        "local verdict for A must be preserved even when release gate is blocked"
    );
    assert_eq!(r1.satisfied_ids, vec!["spec::A::ensures[0]".to_owned()]);
    assert!(r1.violations.iter().any(|v| matches!(
        v,
        ReleaseViolationKind::MissingRequired { id } if id == "spec::B::ensures[0]"
    )));

    // 2. Two proofs of A -> STILL BLOCKED (counts never substitute for unique IDs!).
    let two_a = CandidateReleaseView {
        module_name: "svc".to_owned(),
        local_verdict: ProveVerdict::Proved,
        entries: vec![ev_a.clone(), ev_a.clone()],
    };
    let r2 = reconcile_release_set(&baseline, &two_a, true);
    assert!(
        !r2.authorized,
        "two proofs of A must NEVER satisfy missing B"
    );
    assert!(r2.violations.iter().any(|v| matches!(
        v,
        ReleaseViolationKind::MissingRequired { id } if id == "spec::B::ensures[0]"
    )));

    // 3. Same-name B with wrong pointer_width/config (32 vs 64) -> BLOCKED (ConfigMismatch).
    let wrong_cfg_b = make_cand(
        "spec::B::ensures[0]",
        "B",
        32,
        ProofPolicy::StrictHybrid,
        ObligationStatus::ProvedAlethe,
    );
    let r3 = reconcile_release_set(
        &baseline,
        &CandidateReleaseView {
            module_name: "svc".to_owned(),
            local_verdict: ProveVerdict::Proved,
            entries: vec![ev_a.clone(), wrong_cfg_b],
        },
        true,
    );
    assert!(!r3.authorized);
    assert!(r3.violations.iter().any(|v| matches!(
        v,
        ReleaseViolationKind::ConfigMismatch {
            id,
            expected_pointer_width: 64,
            actual_pointer_width: 32
        } if id == "spec::B::ensures[0]"
    )));

    // 4. Stale / expired / revoked B -> BLOCKED (StaleEvidence).
    let mut stale_b = ev_b.clone();
    stale_b.freshly_verified_or_replayed = false;
    let r4 = reconcile_release_set(
        &baseline,
        &CandidateReleaseView {
            module_name: "svc".to_owned(),
            local_verdict: ProveVerdict::Proved,
            entries: vec![ev_a.clone(), stale_b],
        },
        true,
    );
    assert!(!r4.authorized);
    assert!(r4.violations.iter().any(|v| matches!(
        v,
        ReleaseViolationKind::StaleEvidence { id, .. } if id == "spec::B::ensures[0]"
    )));

    // 5. Weaker evidence for B: BoundedOnly or ProvedSmtTrusted for StrictHybrid -> BLOCKED (EvidenceDowngraded).
    for (weak_policy, weak_status) in [
        (ProofPolicy::Bounded, ObligationStatus::BoundedOnly),
        (ProofPolicy::Smt, ObligationStatus::ProvedSmtTrusted),
    ] {
        let weak_b = make_cand("spec::B::ensures[0]", "B", 64, weak_policy, weak_status);
        let r5 = reconcile_release_set(
            &baseline,
            &CandidateReleaseView {
                module_name: "svc".to_owned(),
                local_verdict: ProveVerdict::Proved,
                entries: vec![ev_a.clone(), weak_b],
            },
            true,
        );
        assert!(
            !r5.authorized,
            "{weak_status:?} must NOT satisfy StrictHybrid requirement"
        );
        assert!(r5.violations.iter().any(|v| matches!(
            v,
            ReleaseViolationKind::EvidenceDowngraded {
                id,
                required: ProofPolicy::StrictHybrid,
                ..
            } if id == "spec::B::ensures[0]"
        )));
    }

    // 5b. StrictHybrid cannot satisfy StrictLean!
    let strict_lean_baseline = ReleaseBaseline {
        schema_version: RELEASE_BASELINE_SCHEMA_VERSION,
        binding_encoding_version: ReleaseBaseline::CURRENT_BINDING_ENCODING_VERSION,
        baseline_id: "release-strict-lean".to_owned(),
        baseline_sha256: None,
        required_obligations: vec![make_req("lean::B", "B", 64, ProofPolicy::StrictLean)],
    }
    .with_integrity_hash();
    let r5b = reconcile_release_set(
        &strict_lean_baseline,
        &CandidateReleaseView {
            module_name: "svc".to_owned(),
            local_verdict: ProveVerdict::Proved,
            entries: vec![make_cand(
                "lean::B",
                "B",
                64,
                ProofPolicy::StrictHybrid,
                ObligationStatus::ProvedAlethe,
            )],
        },
        true,
    );
    assert!(!r5b.authorized);
    assert!(r5b.violations.iter().any(|v| matches!(
        v,
        ReleaseViolationKind::EvidenceDowngraded {
            required: ProofPolicy::StrictLean,
            ..
        }
    )));

    // 6. Unauthorized assumptions on B -> BLOCKED (UnauthorizedAssumptions).
    let mut assumed_b = ev_b.clone();
    assumed_b
        .used_assumptions
        .insert("axiom::trust_me".to_owned());
    let r6 = reconcile_release_set(
        &baseline,
        &CandidateReleaseView {
            module_name: "svc".to_owned(),
            local_verdict: ProveVerdict::ProvedWithAssumptions,
            entries: vec![ev_a.clone(), assumed_b],
        },
        true,
    );
    assert!(!r6.authorized);
    assert!(r6.violations.iter().any(|v| matches!(
        v,
        ReleaseViolationKind::UnauthorizedAssumptions { id, unauthorized }
            if id == "spec::B::ensures[0]" && unauthorized.contains("axiom::trust_me")
    )));

    // 7. Empty required set when require_non_empty = true -> BLOCKED (EmptyRequiredSet).
    let empty_baseline = ReleaseBaseline {
        schema_version: RELEASE_BASELINE_SCHEMA_VERSION,
        binding_encoding_version: ReleaseBaseline::CURRENT_BINDING_ENCODING_VERSION,
        baseline_id: "empty".to_owned(),
        baseline_sha256: None,
        required_obligations: Vec::new(),
    }
    .with_integrity_hash();
    let r_empty = reconcile_release_set(&empty_baseline, &only_a, true);
    assert!(!r_empty.authorized);
    assert!(
        r_empty
            .violations
            .iter()
            .any(|v| matches!(v, ReleaseViolationKind::EmptyRequiredSet))
    );

    // 8. Freshly re-verified A & B meeting StrictHybrid -> PASS (`B ⊆ C` satisfied!).
    let complete = CandidateReleaseView {
        module_name: "svc".to_owned(),
        local_verdict: ProveVerdict::Proved,
        entries: vec![ev_a.clone(), ev_b.clone()],
    };
    let r_ok = reconcile_release_set(&baseline, &complete, true);
    assert!(
        r_ok.authorized,
        "freshly verified A & B meeting policy MUST pass: {:?}",
        r_ok.violations
    );
    assert_eq!(r_ok.satisfied_ids.len(), 2);
    assert!(r_ok.violations.is_empty());

    // 9. Pending branch deleting B or relaxing B's policy in its own baseline -> BLOCKED (BaselineTampered)!
    let reviewed_bytes = baseline.to_json().into_bytes();

    let mut deleted_b_baseline = baseline.clone();
    deleted_b_baseline.required_obligations.pop();
    deleted_b_baseline = deleted_b_baseline.with_integrity_hash();
    let deleted_bytes = deleted_b_baseline.to_json().into_bytes();
    assert!(matches!(
        verify_baseline_unchanged(&reviewed_bytes, &deleted_bytes),
        Err(ReleaseViolationKind::BaselineTampered { ref reason }) if reason.contains("deleted required obligation")
    ));
    let r_del = reconcile_release_set_with_reviewed_baseline(
        &reviewed_bytes,
        Some(&deleted_bytes),
        &complete,
        true,
    );
    assert!(!r_del.authorized);
    assert!(
        r_del
            .violations
            .iter()
            .any(|v| matches!(v, ReleaseViolationKind::BaselineTampered { .. }))
    );

    let mut relaxed_policy_baseline = baseline.clone();
    relaxed_policy_baseline.required_obligations[1].min_policy = ProofPolicy::Smt;
    relaxed_policy_baseline = relaxed_policy_baseline.with_integrity_hash();
    let relaxed_bytes = relaxed_policy_baseline.to_json().into_bytes();
    assert!(matches!(
        verify_baseline_unchanged(&reviewed_bytes, &relaxed_bytes),
        Err(ReleaseViolationKind::BaselineTampered { ref reason }) if reason.contains("relaxed min_policy")
    ));
    let r_relax = reconcile_release_set_with_reviewed_baseline(
        &reviewed_bytes,
        Some(&relaxed_bytes),
        &complete,
        true,
    );
    assert!(!r_relax.authorized);
    assert!(
        r_relax
            .violations
            .iter()
            .any(|v| matches!(v, ReleaseViolationKind::BaselineTampered { .. }))
    );
}

// ============================================================================
// §7.3 Public Commitment Compatibility Check
// ============================================================================

#[test]
fn public_contract_compatibility_checks_contra_and_covariant_rules() {
    let old = base_contract("calc", &["0 <= x && x < 100"], &["result >= 0"]);

    // 1. Weakening requires (dropping upper bound) + strengthening ensures -> Compatible!
    let compat_new = base_contract("calc", &["0 <= x"], &["result >= 0 && result == x + 1"]);
    assert!(matches!(
        check_public_compatibility(&old, &compat_new),
        CompatVerdict::Compatible { .. }
    ));

    // 2. Weakening requires via numeric bound (x >= 10 -> x >= 0) + strengthening ensures (result >= 0 -> result > 0) -> Compatible!
    let old_num = base_contract("calc", &["x >= 10"], &["result >= 0"]);
    let new_num = base_contract("calc", &["x >= 0"], &["result > 0"]);
    assert!(matches!(
        check_public_compatibility(&old_num, &new_num),
        CompatVerdict::Compatible { .. }
    ));

    // 3. Strengthening requires (0 <= x -> 10 <= x) -> Incompatible!
    let stronger_req = base_contract("calc", &["10 <= x && x < 100"], &["result >= 0"]);
    assert!(matches!(
        check_public_compatibility(&old, &stronger_req),
        CompatVerdict::Incompatible { .. }
    ));

    // 4. Weakening ensures (result > 0 -> result >= 0) -> Incompatible!
    let old_pos = base_contract("calc", &["x >= 0"], &["result > 0"]);
    let weaker_ens = base_contract("calc", &["x >= 0"], &["result >= 0"]);
    assert!(matches!(
        check_public_compatibility(&old_pos, &weaker_ens),
        CompatVerdict::Incompatible { .. }
    ));

    // 5. Adding unauthorized assumption -> Incompatible!
    let mut assumed = old.clone();
    assumed
        .assumptions
        .insert("axiom::unsafe_shortcut".to_owned());
    assert!(matches!(
        check_public_compatibility(&old, &assumed),
        CompatVerdict::Incompatible { .. }
    ));

    // 6. Stronger env_requires / expanded writes / expanded exits / weakened policy -> Incompatible!
    let mut extra_env = old.clone();
    extra_env
        .env_requires
        .insert("stable global_cfg".to_owned());
    assert!(matches!(
        check_public_compatibility(&old, &extra_env),
        CompatVerdict::Incompatible { .. }
    ));

    let mut extra_writes = old.clone();
    extra_writes.writes.insert("heap_state".to_owned());
    assert!(matches!(
        check_public_compatibility(&old, &extra_writes),
        CompatVerdict::Incompatible { .. }
    ));

    let mut extra_exits = old.clone();
    extra_exits.exits.insert("trap::div_zero".to_owned());
    assert!(matches!(
        check_public_compatibility(&old, &extra_exits),
        CompatVerdict::Incompatible { .. }
    ));

    let mut weaker_policy = old.clone();
    weaker_policy.min_policy = ProofPolicy::Smt;
    assert!(matches!(
        check_public_compatibility(&old, &weaker_policy),
        CompatVerdict::Incompatible { .. }
    ));

    // 7. Model/domain change -> NeedsReview (never silently Compatible!).
    let mut model_diff = old.clone();
    model_diff.model_domain_fp = "model_fp_v2".to_owned();
    assert!(matches!(
        check_public_compatibility(&old, &model_diff),
        CompatVerdict::NeedsReview { .. }
    ));

    // 8. Wire into reconcile_release_set: evolved proposition with valid CompatJustification passes,
    //    while incompatible evolution fails closed!
    let mut req = make_req(
        "spec::calc::ensures[0]",
        "calc",
        64,
        ProofPolicy::StrictHybrid,
    );
    req.public_contract = Some(old.clone());
    let baseline = ReleaseBaseline {
        schema_version: RELEASE_BASELINE_SCHEMA_VERSION,
        binding_encoding_version: ReleaseBaseline::CURRENT_BINDING_ENCODING_VERSION,
        baseline_id: "compat-rel".to_owned(),
        baseline_sha256: None,
        required_obligations: vec![req],
    }
    .with_integrity_hash();

    let mut evolved_ok = make_cand(
        "spec::calc::ensures[0]",
        "calc",
        64,
        ProofPolicy::StrictHybrid,
        ObligationStatus::ProvedAlethe,
    );
    evolved_ok.proposition_fp = "prop_fp::calc_v2".to_owned();
    evolved_ok.compat_proof = Some(CompatJustification {
        old_contract: old.clone(),
        new_contract: compat_new,
    });
    let rec_ok = reconcile_release_set(
        &baseline,
        &CandidateReleaseView {
            module_name: "m".to_owned(),
            local_verdict: ProveVerdict::Proved,
            entries: vec![evolved_ok.clone()],
        },
        true,
    );
    assert!(
        rec_ok.authorized,
        "compatible contract evolution should pass: {:?}",
        rec_ok.violations
    );

    let mut evolved_bad = evolved_ok;
    evolved_bad.compat_proof = Some(CompatJustification {
        old_contract: old,
        new_contract: stronger_req,
    });
    let rec_bad = reconcile_release_set(
        &baseline,
        &CandidateReleaseView {
            module_name: "m".to_owned(),
            local_verdict: ProveVerdict::Proved,
            entries: vec![evolved_bad],
        },
        true,
    );
    assert!(!rec_bad.authorized);
    assert!(
        rec_bad
            .violations
            .iter()
            .any(|v| matches!(v, ReleaseViolationKind::IncompatibleContract { .. }))
    );
}

// ============================================================================
// End-to-End Real Prover + Release Baseline + InputView Overlays & Cancellation
// ============================================================================

#[test]
fn real_proved_module_baseline_reconciliation_and_input_view_overlays() {
    let dir = temp_dir("real-e2e");
    let main_zil = dir.join("main.zil");
    let main_zilp = dir.join("main.zilp");

    let zil_src = r#"pub fn fn_a(x: i64) -> i64 {
    return x + 1;
}

pub fn fn_b(y: i64) -> i64 {
    return y + 2;
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let zilp_both = r#"#spec fn_a {
    requires 0 <= x && x < 100
    no_trap
    ensures result == x + 1
}

#spec fn_b {
    requires 0 <= y && y < 100
    no_trap
    ensures result == y + 2
}
"#;
    write_file(&main_zil, zil_src);
    write_file(&main_zilp, zilp_both);

    let mut cli_opts = ProveCliOptions::default();
    cli_opts.prove.policy = Some(ProofPolicy::StrictHybrid);
    cli_opts.prove.solver = SmtSolver::Cvc5;
    cli_opts.prove.strict = true;

    // 1. Prove on disk via `prove_path` (which delegates to `prove_input_view_report`) and snapshot baseline B.
    let rep_full = prove_path(&main_zil, &cli_opts);
    assert!(
        rep_full.is_proved(),
        "full proof failed: verdict={:?} failures={:?}",
        rep_full.verdict(),
        rep_full.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
    let proved_full = rep_full.proved.as_ref().expect("proved full");
    let baseline = ReleaseBaseline::from_proved_module(
        proved_full,
        "real-baseline-v1",
        64,
        ProofPolicy::StrictHybrid,
    );
    assert!(
        baseline.required_obligations.len() >= 2,
        "baseline must capture both fn_a and fn_b obligations: {:?}",
        baseline.required_obligations
    );

    // 2. Reconciling full strict run against baseline -> AUTHORIZED!
    let full_view = CandidateReleaseView::from_proved_module(proved_full, 64);
    let rec_full = reconcile_release_set(&baseline, &full_view, true);
    assert!(
        rec_full.authorized,
        "matching strict run must pass release gate: {:?}",
        rec_full.violations
    );

    // 3. Reconciling a downgraded non-strict Z3 run against StrictHybrid baseline -> BLOCKED!
    let mut z3_opts = ProveCliOptions::default();
    z3_opts.prove.policy = Some(ProofPolicy::Smt);
    z3_opts.prove.solver = SmtSolver::Z3;
    let rep_z3 = prove_path(&main_zil, &z3_opts);
    assert!(rep_z3.is_proved());
    let z3_view = CandidateReleaseView::from_proved_module(rep_z3.proved.as_ref().unwrap(), 64);
    let rec_z3 = reconcile_release_set(&baseline, &z3_view, true);
    assert!(
        !rec_z3.authorized,
        "non-strict SmtTrusted run MUST NOT satisfy StrictHybrid baseline"
    );
    assert!(
        rec_z3
            .violations
            .iter()
            .any(|v| matches!(v, ReleaseViolationKind::EvidenceDowngraded { .. }))
    );

    // 4. Overlay `.zilp` dropping fn_b's spec (unsaved in-memory edit via `InputView`) ->
    //    local verdict is STILL Proved (for fn_a), while release baseline is BLOCKED!
    let zilp_only_a = r#"#spec fn_a {
    requires 0 <= x && x < 100
    no_trap
    ensures result == x + 1
}
"#;
    let overlay_only_a = OverlayInputView::with_disk_fallback(
        2,
        [(main_zilp.clone(), OverlayEntry::text(zilp_only_a, Some(2)))],
    );
    let proved_only_a = prove_input_view(&main_zil, &overlay_only_a, &cli_opts.prove, None)
        .expect("prove_input_view with overlay .zilp should succeed");
    assert_eq!(proved_only_a.policy_verdict(), ProveVerdict::Proved);
    let only_a_view = CandidateReleaseView::from_proved_module(&proved_only_a, 64);
    let rec_only_a = reconcile_release_set(&baseline, &only_a_view, true);
    assert!(!rec_only_a.authorized);
    assert_eq!(rec_only_a.local_verdict, ProveVerdict::Proved);
    assert!(rec_only_a.violations.iter().any(|v| matches!(
        v,
        ReleaseViolationKind::MissingRequired { id } if id.contains("fn_b")
    )));

    // 5. Masking `.zilp` as `OverlayEntry::Deleted` in `InputView` -> 0 specs -> NoGoals!
    let overlay_deleted_zilp =
        OverlayInputView::with_disk_fallback(3, [(main_zilp.clone(), OverlayEntry::Deleted)]);
    let proved_deleted = prove_input_view(&main_zil, &overlay_deleted_zilp, &cli_opts.prove, None)
        .expect("prove_input_view with deleted .zilp returns ProvedModule(NoGoals)");
    assert_eq!(
        proved_deleted.policy_verdict(),
        ProveVerdict::NoGoals,
        "deleted .zilp overlay must yield NoGoals, never stale disk sidecar"
    );

    // 6. Cooperative CancellationToken cancels before solver runs!
    let cancel = CancellationToken::new();
    cancel.cancel();
    let mut cancel_opts = cli_opts.clone();
    cancel_opts.prove.cancellation = Some(cancel);
    cancel_opts.prove.level = VerificationLevel::Smt;
    let rep_cancel = prove_input_view_report(&main_zil, &overlay_only_a, &cancel_opts, None);
    assert_eq!(rep_cancel.status, ResultCategory::Cancelled);

    let _ = fs::remove_dir_all(&dir);
}

// ============================================================================
// Boss P0 Release Gate Soundness Counterexamples (Disk-Persisted JSON Baselines)
// ============================================================================

fn strict_hybrid_cli_opts() -> ProveCliOptions {
    let mut cli_opts = ProveCliOptions::default();
    cli_opts.prove.policy = Some(ProofPolicy::StrictHybrid);
    cli_opts.prove.solver = SmtSolver::Cvc5;
    cli_opts.prove.strict = true;
    cli_opts
}

fn prove_and_persist_baseline(
    dir: &Path,
    file_name: &str,
    src: &str,
    baseline_id: &str,
) -> (PathBuf, PathBuf, ReleaseBaseline) {
    let zil_path = dir.join(file_name);
    write_file(&zil_path, src);
    let opts = strict_hybrid_cli_opts();
    let rep = prove_path(&zil_path, &opts);
    assert!(
        rep.is_proved(),
        "baseline source `{file_name}` must prove cleanly under StrictHybrid: verdict={:?} failures={:?}",
        rep.verdict(),
        rep.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
    let proved = rep.proved.as_ref().expect("proved baseline module");
    let baseline =
        ReleaseBaseline::from_proved_module(proved, baseline_id, 64, ProofPolicy::StrictHybrid);
    assert!(
        !baseline.required_obligations.is_empty(),
        "baseline `{baseline_id}` must capture at least one required obligation"
    );
    let baseline_path = dir.join(format!("{baseline_id}.baseline.json"));
    write_file(&baseline_path, &baseline.to_json());
    let reloaded_json = fs::read_to_string(&baseline_path).expect("read persisted baseline JSON");
    let reloaded = ReleaseBaseline::from_json(&reloaded_json).expect("reload persisted baseline");
    assert_eq!(reloaded, baseline);
    assert!(reloaded.verify_integrity().is_ok());
    (zil_path, baseline_path, reloaded)
}

#[test]
fn boss_release_gate_post_hidden_visibility_reduction_must_block() {
    let dir = temp_dir("boss-post-hidden");
    let orig_src = r#"pub fn f() -> i32 {
    return 42;
}

pub #spec f {
    ensures result == 42
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let (zil_path, baseline_path, baseline) =
        prove_and_persist_baseline(&dir, "main.zil", orig_src, "post-hidden-v1");
    assert_eq!(
        baseline.required_obligations[0].block_visibility,
        BlockVisibility::Public,
        "pub #spec must be recorded as Public in baseline"
    );

    // Same-program unchanged -> AUTHORIZED!
    let opts = strict_hybrid_cli_opts();
    let rep_same = prove_path(&zil_path, &opts);
    let proved_same = rep_same.proved.as_ref().expect("proved unchanged");
    let view_same = CandidateReleaseView::from_proved_module(proved_same, 64);
    let mut rec_same = reconcile_release_set(&baseline, &view_same, true);
    rec_same.baseline_source_path = Some(baseline_path.display().to_string());
    assert!(
        rec_same.authorized,
        "unchanged program must be authorized: {:?}",
        rec_same.violations
    );
    let cli_json = render_prove_cli_json(proved_same, Some(1), None, true, Some(&rec_same));
    assert!(cli_json.contains("\"baseline_source_path\":"));
    assert!(cli_json.contains("\"baseline_sha256\":"));

    // Mutate ONLY `pub #spec` -> private `#spec` (keeping `pub fn f` public) -> MUST BLOCK!
    let hidden_src = r#"pub fn f() -> i32 {
    return 42;
}

#spec f {
    ensures result == 42
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let hidden_path = dir.join("hidden.zil");
    write_file(&hidden_path, hidden_src);
    let rep_hidden = prove_path(&hidden_path, &opts);
    assert!(rep_hidden.is_proved());
    let proved_hidden = rep_hidden.proved.as_ref().expect("proved hidden");
    let view_hidden = CandidateReleaseView::from_proved_module(proved_hidden, 64);
    let rec_hidden = reconcile_release_set(&baseline, &view_hidden, true);
    assert!(
        !rec_hidden.authorized,
        "hiding `pub #spec` behind private `#spec` MUST NOT be authorized"
    );
    assert_eq!(rec_hidden.local_verdict, ProveVerdict::Proved);
    assert!(
        rec_hidden.violations.iter().any(|v| matches!(
            v,
            ReleaseViolationKind::VisibilityReduced {
                required: BlockVisibility::Public,
                actual: BlockVisibility::Private,
                ..
            }
        )),
        "expected VisibilityReduced violation, got: {:?}",
        rec_hidden.violations
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn boss_release_gate_no_trap_precondition_strengthen_blocks_and_weaken_authorizes() {
    let dir = temp_dir("boss-no-trap-pre");
    let opts = strict_hybrid_cli_opts();

    // Case 2 (`no-trap-pre`): unconditional `pub #spec id { no_trap }` -> adding `requires x == 0` MUST BLOCK!
    let uncond_src = r#"pub fn id(x: i32) -> i32 {
    return x;
}

pub #spec id {
    no_trap
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let cond_src = r#"pub fn id(x: i32) -> i32 {
    return x;
}

pub #spec id {
    requires x == 0
    no_trap
}

pub fn main() -> i32 {
    return 0;
}
"#;

    let (uncond_path, _, baseline_uncond) =
        prove_and_persist_baseline(&dir, "uncond.zil", uncond_src, "no-trap-uncond-v1");

    // Same program unchanged -> AUTHORIZED!
    let rep_same = prove_path(&uncond_path, &opts);
    let rec_same = reconcile_release_set(
        &baseline_uncond,
        &CandidateReleaseView::from_proved_module(rep_same.proved.as_ref().unwrap(), 64),
        true,
    );
    assert!(
        rec_same.authorized,
        "unchanged unconditional no_trap must authorize: {:?}",
        rec_same.violations
    );

    // Mutate to `requires x == 0; no_trap` -> MUST BLOCK as IncompatibleContract!
    let cond_path = dir.join("cond.zil");
    write_file(&cond_path, cond_src);
    let rep_cond = prove_path(&cond_path, &opts);
    assert!(rep_cond.is_proved());
    let view_cond = CandidateReleaseView::from_proved_module(rep_cond.proved.as_ref().unwrap(), 64);
    let rec_strengthen = reconcile_release_set(&baseline_uncond, &view_cond, true);
    assert!(
        !rec_strengthen.authorized,
        "strengthening unconditional `no_trap` with `requires x == 0` MUST BLOCK"
    );
    assert!(
        rec_strengthen
            .violations
            .iter()
            .any(|v| matches!(v, ReleaseViolationKind::IncompatibleContract { .. })),
        "expected IncompatibleContract when adding requires x == 0, got: {:?}",
        rec_strengthen.violations
    );

    // Case 3 (`no-trap-weaken-pre-ok`): baseline has `requires x == 0; no_trap`, candidate weakens
    // to unconditional `no_trap` -> Compatible & AUTHORIZED!
    let (_, _, baseline_cond) =
        prove_and_persist_baseline(&dir, "cond_base.zil", cond_src, "no-trap-cond-v1");
    let view_uncond =
        CandidateReleaseView::from_proved_module(rep_same.proved.as_ref().unwrap(), 64);
    let rec_weaken = reconcile_release_set(&baseline_cond, &view_uncond, true);
    assert!(
        rec_weaken.authorized,
        "weakening `requires x == 0; no_trap` to unconditional `no_trap` MUST be compatible & authorized: {:?}",
        rec_weaken.violations
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn boss_release_gate_post_changed_twofunc_only_a_narrow_unsafe_and_forged_evidence() {
    let dir = temp_dir("boss-release-matrix");
    let opts = strict_hybrid_cli_opts();

    // Case 4 (`post-changed`): constant return & ensures changed `7 -> 42` -> BLOCKED!
    let post7_src = r#"pub fn c() -> i32 {
    return 7;
}

pub #spec c {
    ensures result == 7
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let post42_src = r#"pub fn c() -> i32 {
    return 42;
}

pub #spec c {
    ensures result == 42
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let (_, _, baseline_post7) =
        prove_and_persist_baseline(&dir, "post7.zil", post7_src, "post-7-v1");
    let post42_path = dir.join("post42.zil");
    write_file(&post42_path, post42_src);
    let rep_post42 = prove_path(&post42_path, &opts);
    assert!(rep_post42.is_proved());
    let rec_post_changed = reconcile_release_set(
        &baseline_post7,
        &CandidateReleaseView::from_proved_module(rep_post42.proved.as_ref().unwrap(), 64),
        true,
    );
    assert!(
        !rec_post_changed.authorized,
        "changing ensures result == 7 to result == 42 MUST BLOCK"
    );
    assert!(
        rec_post_changed
            .violations
            .iter()
            .any(|v| matches!(v, ReleaseViolationKind::IncompatibleContract { .. })),
        "expected IncompatibleContract for post-changed, got: {:?}",
        rec_post_changed.violations
    );

    // Case 5 (`twofunc-onlyA`): delete `B` -> `A` remains locally `Proved`, release BLOCKED!
    let twofunc_src = r#"pub fn fn_a() -> i32 {
    return 1;
}

pub fn fn_b() -> i32 {
    return 2;
}

pub #spec fn_a {
    ensures result == 1
}

pub #spec fn_b {
    ensures result == 2
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let only_a_src = r#"pub fn fn_a() -> i32 {
    return 1;
}

pub #spec fn_a {
    ensures result == 1
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let (_, _, baseline_two) =
        prove_and_persist_baseline(&dir, "twofunc.zil", twofunc_src, "twofunc-v1");
    let only_a_path = dir.join("only_a.zil");
    write_file(&only_a_path, only_a_src);
    let rep_only_a = prove_path(&only_a_path, &opts);
    assert!(rep_only_a.is_proved());
    let rec_only_a = reconcile_release_set(
        &baseline_two,
        &CandidateReleaseView::from_proved_module(rep_only_a.proved.as_ref().unwrap(), 64),
        true,
    );
    assert!(!rec_only_a.authorized);
    assert_eq!(rec_only_a.local_verdict, ProveVerdict::Proved);
    assert!(
        rec_only_a.violations.iter().any(
            |v| matches!(v, ReleaseViolationKind::MissingRequired { id } if id.contains("fn_b"))
        ),
        "expected MissingRequired for deleted fn_b, got: {:?}",
        rec_only_a.violations
    );

    // Case 6 (`narrow-unsafe`): change body to `x + 1` and strengthen precondition -> BLOCKED!
    let safe_id_src = r#"pub fn f(x: i32) -> i32 {
    return x;
}

pub #spec f {
    no_trap
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let narrow_add_src = r#"pub fn f(x: i32) -> i32 {
    return x + 1;
}

pub #spec f {
    requires 0 <= x && x < 100
    no_trap
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let (_, _, baseline_safe) =
        prove_and_persist_baseline(&dir, "safe_id.zil", safe_id_src, "narrow-unsafe-v1");
    let narrow_path = dir.join("narrow_add.zil");
    write_file(&narrow_path, narrow_add_src);
    let rep_narrow = prove_path(&narrow_path, &opts);
    assert!(rep_narrow.is_proved());
    let rec_narrow = reconcile_release_set(
        &baseline_safe,
        &CandidateReleaseView::from_proved_module(rep_narrow.proved.as_ref().unwrap(), 64),
        true,
    );
    assert!(
        !rec_narrow.authorized,
        "narrowing unconditional no_trap to requires 0 <= x && x < 100 on x + 1 MUST BLOCK"
    );
    assert!(
        rec_narrow
            .violations
            .iter()
            .any(|v| matches!(v, ReleaseViolationKind::IncompatibleContract { .. })),
        "expected IncompatibleContract for narrow-unsafe, got: {:?}",
        rec_narrow.violations
    );

    // Case 7 (Real ProofRecord evidence verification): forged `ProvedAlethe` status with NO
    // backing ProofRecord in TrustLedger MUST be rejected with MissingProofEvidence!
    let mut forged_proved = rep_post42.proved.clone().expect("proved post42");
    let baseline_post42 = ReleaseBaseline::from_proved_module(
        &forged_proved,
        "forged-evidence-v1",
        64,
        ProofPolicy::StrictHybrid,
    );
    forged_proved.trust_ledger.smt_checked_proofs.clear();
    forged_proved.trust_ledger.kernel_checked_lemmas.clear();
    forged_proved.trust_ledger.lean_checked_theorems.clear();
    let forged_view = CandidateReleaseView::from_proved_module(&forged_proved, 64);
    let rec_forged = reconcile_release_set(&baseline_post42, &forged_view, true);
    assert!(
        !rec_forged.authorized,
        "status=ProvedAlethe with zero backing ProofRecords MUST BLOCK"
    );
    assert!(
        rec_forged
            .violations
            .iter()
            .any(|v| matches!(v, ReleaseViolationKind::MissingProofEvidence { .. })),
        "expected MissingProofEvidence violation, got: {:?}",
        rec_forged.violations
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn boss_release_gate_rem_guard_false_proof_must_be_refuted_and_blocked() {
    let dir = temp_dir("boss-rem-guard-rel");
    let opts = strict_hybrid_cli_opts();

    let orig_src = r#"pub fn f(x: i32) -> i32 {
    return 42;
}

pub #spec f {
    ensures result == 42
}

pub fn main() -> i32 {
    return f(0);
}
"#;
    let (_, _, baseline) =
        prove_and_persist_baseline(&dir, "branch_orig.zil", orig_src, "rem-guard-v1");

    // Boss's exact P0 veto counterexample: at x == -2147483648, `x % (-1i32)` is NORMAL (0),
    // so `f(-2147483648)` returns 7 != 42. Both strict proof AND fixed-baseline release gate
    // MUST reject it!
    let buggy_src = r#"pub fn f(x: i32) -> i32 {
    if x == -2147483648 {
        let r = x % (-1i32);
        return 7;
    }
    return 42;
}

pub #spec f {
    ensures result == 42
}

pub fn main() -> i32 {
    return f(-2147483648);
}
"#;
    let buggy_path = dir.join("branch_buggy.zil");
    write_file(&buggy_path, buggy_src);
    let rep_buggy = prove_path(&buggy_path, &opts);
    assert_eq!(
        rep_buggy.policy_verdict(),
        Some(ProveVerdict::Refuted),
        "Boss rem-guard counterexample MUST be Refuted under StrictHybrid, got policy_verdict={:?}",
        rep_buggy.policy_verdict()
    );
    let proved_buggy = rep_buggy.proved.as_ref().expect("proved report for buggy");
    let view_buggy = CandidateReleaseView::from_proved_module(proved_buggy, 64);
    let rec_buggy = reconcile_release_set(&baseline, &view_buggy, true);
    assert!(
        !rec_buggy.authorized,
        "Boss rem-guard counterexample MUST NEVER be authorized by fixed release baseline!"
    );
    assert_eq!(rec_buggy.local_verdict, ProveVerdict::Refuted);

    let _ = fs::remove_dir_all(&dir);
}

// ============================================================================
// Boss Round-2 P0-2: Parameter-Positional Binding & Unconditional Signature Checks
// ============================================================================

#[test]
fn boss_r2_p0_2_param_swap_must_block() {
    let dir = temp_dir("boss-r2-p0-2-param-swap");
    let opts = strict_hybrid_cli_opts();

    // Boss's exact P0-2 counterexample:
    // Original: `next(a: i32, b: i32) -> i32` with `requires a < 2147483647; no_trap`.
    // Caller `next(7, 2147483647)` returned 8 before.
    let orig_src = r#"pub fn next(a: i32, b: i32) -> i32 {
    return a + 1;
}

pub #spec next {
    requires a < 2147483647
    no_trap
}

pub fn main() -> i32 {
    return next(7, 2147483647);
}
"#;
    let (_, _, baseline) =
        prove_and_persist_baseline(&dir, "orig.zil", orig_src, "r2-p0-2-param-swap-v1");
    let base_pc = baseline.required_obligations[0]
        .public_contract
        .as_ref()
        .expect("baseline must carry public_contract");
    assert!(
        base_pc
            .requires_clauses
            .iter()
            .any(|c| c.contains("__zil_fp_0")),
        "baseline requires must be bound positionally to __zil_fp_0: {:?}",
        base_pc.requires_clauses
    );

    // Modified: ONLY swap parameter order `(b: i32, a: i32)` keeping spec text identical!
    // Caller `next(7, 2147483647)` now TRAPS! Candidate proves locally, release gate MUST BLOCK!
    let swapped_src = r#"pub fn next(b: i32, a: i32) -> i32 {
    return a + 1;
}

pub #spec next {
    requires a < 2147483647
    no_trap
}

pub fn main() -> i32 {
    return next(2147483647, 7);
}
"#;
    let swapped_path = dir.join("swapped.zil");
    write_file(&swapped_path, swapped_src);
    let rep_swapped = prove_path(&swapped_path, &opts);
    assert!(
        rep_swapped.is_proved(),
        "swapped candidate must still prove locally: verdict={:?} failures={:?}",
        rep_swapped.verdict(),
        rep_swapped
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.failures)
    );
    let proved_swapped = rep_swapped.proved.as_ref().expect("proved swapped");
    let view_swapped = CandidateReleaseView::from_proved_module(proved_swapped, 64);
    let cand_entry = view_swapped
        .entries
        .iter()
        .find(|e| e.id == baseline.required_obligations[0].id)
        .expect("candidate entry for next");
    let cand_pc = cand_entry
        .public_contract
        .as_ref()
        .expect("candidate must carry public_contract");
    assert!(
        cand_pc
            .requires_clauses
            .iter()
            .any(|c| c.contains("__zil_fp_1")),
        "swapped requires must be bound positionally to __zil_fp_1: {:?}",
        cand_pc.requires_clauses
    );

    let rec = reconcile_release_set(&baseline, &view_swapped, true);
    assert!(
        !rec.authorized,
        "parameter swap `(a, b) -> (b, a)` with `requires a < 2147483647` MUST BLOCK release!"
    );
    assert_eq!(rec.local_verdict, ProveVerdict::Proved);
    assert!(
        rec.violations.iter().any(|v| matches!(
            v,
            ReleaseViolationKind::IncompatibleContract { .. }
                | ReleaseViolationKind::NeedsReview { .. }
        )),
        "expected IncompatibleContract/NeedsReview for param swap, got: {:?}",
        rec.violations
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn boss_r2_p0_2_signature_type_changes_must_block() {
    let dir = temp_dir("boss-r2-p0-2-sig-types");
    let opts = strict_hybrid_cli_opts();

    let orig_src = r#"pub fn next(a: i32, b: i32) -> i32 {
    return a + 1;
}

pub #spec next {
    requires a < 100
    no_trap
}

pub fn main() -> i32 {
    return next(7, 0);
}
"#;
    let (_, baseline_path, baseline) =
        prove_and_persist_baseline(&dir, "orig.zil", orig_src, "r2-p0-2-sig-types-v1");

    // 1. i32 -> i8 (both params and return type)
    let i8_src = r#"pub fn next(a: i8, b: i8) -> i8 {
    return a + 1;
}

pub #spec next {
    requires a < 100
    no_trap
}

pub fn main() -> i32 {
    let _ = next(7i8, 0i8);
    return 0;
}
"#;

    // 2. i32 -> u32 (both params and return type)
    let u32_src = r#"pub fn next(a: u32, b: u32) -> u32 {
    return a + 1;
}

pub #spec next {
    requires a < 100
    no_trap
}

pub fn main() -> i32 {
    let _ = next(7u32, 0u32);
    return 0;
}
"#;

    // 3. Return type change i32 -> i64
    let ret_i64_src = r#"pub fn next(a: i32, b: i32) -> i64 {
    let _ = a + 1;
    return 0i64;
}

pub #spec next {
    requires a < 100
    no_trap
}

pub fn main() -> i32 {
    let _ = next(7, 0);
    return 0;
}
"#;

    // 4. Second (unused) param type change (i32, i32) -> (i32, i64)
    let second_param_i64_src = r#"pub fn next(a: i32, b: i64) -> i32 {
    return a + 1;
}

pub #spec next {
    requires a < 100
    no_trap
}

pub fn main() -> i32 {
    return next(7, 0i64);
}
"#;

    for (tag, src) in [
        ("i8", i8_src),
        ("u32", u32_src),
        ("ret_i64", ret_i64_src),
        ("second_param_i64", second_param_i64_src),
    ] {
        let p = dir.join(format!("cand_{tag}.zil"));
        write_file(&p, src);
        let rep = prove_path(&p, &opts);
        assert!(
            rep.is_proved(),
            "signature variant `{tag}` must prove cleanly locally: verdict={:?} failures={:?}",
            rep.verdict(),
            rep.proved.as_ref().map(|m| &m.trust_ledger.failures)
        );
        let proved = rep.proved.as_ref().expect("proved variant");
        let view = CandidateReleaseView::from_proved_module(proved, 64);
        let rec = reconcile_release_set(&baseline, &view, true);
        assert!(
            !rec.authorized,
            "signature type change `{tag}` MUST BLOCK release gate!"
        );
        assert_eq!(rec.local_verdict, ProveVerdict::Proved);
        assert!(
            rec.violations.iter().any(|v| matches!(
                v,
                ReleaseViolationKind::IncompatibleContract { reasons, .. }
                    if reasons.iter().any(|r| r.contains("signature/type fingerprint changed"))
            )),
            "expected IncompatibleContract with signature change reason for `{tag}`, got: {:?}",
            rec.violations
        );
    }

    // Verify tampering with persisted baseline's `public_contract.signature_fp` is rejected!
    let reviewed_bytes = fs::read(&baseline_path).expect("read baseline bytes");
    let mut tampered = baseline.clone();
    tampered.required_obligations[0]
        .public_contract
        .as_mut()
        .expect("public_contract")
        .signature_fp = "spec_clause::no_trap::tampered_sig".to_owned();
    tampered = tampered.with_integrity_hash();
    let tampered_bytes = tampered.to_json().into_bytes();
    assert!(matches!(
        verify_baseline_unchanged(&reviewed_bytes, &tampered_bytes),
        Err(ReleaseViolationKind::BaselineTampered { ref reason })
            if reason.contains("altered public_contract.signature_fp")
    ));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn boss_r2_p0_2_ensures_param_swap_must_block() {
    let dir = temp_dir("boss-r2-p0-2-ensures-swap");
    let opts = strict_hybrid_cli_opts();

    let orig_src = r#"pub fn pick(a: i32, b: i32) -> i32 {
    return a;
}

pub #spec pick {
    ensures result == a
}

pub fn main() -> i32 {
    return pick(1, 2);
}
"#;
    let (_, _, baseline) =
        prove_and_persist_baseline(&dir, "orig.zil", orig_src, "r2-p0-2-ensures-swap-v1");

    let swapped_src = r#"pub fn pick(b: i32, a: i32) -> i32 {
    return a;
}

pub #spec pick {
    ensures result == a
}

pub fn main() -> i32 {
    return pick(2, 1);
}
"#;
    let swapped_path = dir.join("swapped.zil");
    write_file(&swapped_path, swapped_src);
    let rep = prove_path(&swapped_path, &opts);
    assert!(
        rep.is_proved(),
        "swapped ensures candidate must prove locally: verdict={:?} failures={:?}",
        rep.verdict(),
        rep.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
    let view = CandidateReleaseView::from_proved_module(rep.proved.as_ref().unwrap(), 64);
    let rec = reconcile_release_set(&baseline, &view, true);
    assert!(
        !rec.authorized,
        "parameter swap `(a, b) -> (b, a)` with `ensures result == a` MUST BLOCK release!"
    );
    assert_eq!(rec.local_verdict, ProveVerdict::Proved);
    assert!(
        rec.violations
            .iter()
            .any(|v| matches!(v, ReleaseViolationKind::IncompatibleContract { .. })),
        "expected IncompatibleContract for ensures param swap, got: {:?}",
        rec.violations
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn boss_r2_p0_2_benign_alpha_rename_authorizes() {
    let dir = temp_dir("boss-r2-p0-2-alpha-rename");
    let opts = strict_hybrid_cli_opts();

    let orig_src = r#"pub fn next(a: i32, b: i32) -> i32 {
    return a + 1;
}

pub #spec next {
    requires a < 2147483647
    no_trap
    ensures result == a + 1
}

pub fn main() -> i32 {
    return next(7, 2147483647);
}
"#;
    let (_, _, baseline) =
        prove_and_persist_baseline(&dir, "orig.zil", orig_src, "r2-p0-2-alpha-rename-v1");

    let renamed_src = r#"pub fn next(x: i32, y: i32) -> i32 {
    return x + 1;
}

pub #spec next {
    requires x < 2147483647
    no_trap
    ensures result == x + 1
}

pub fn main() -> i32 {
    return next(7, 2147483647);
}
"#;
    let renamed_path = dir.join("renamed.zil");
    write_file(&renamed_path, renamed_src);
    let rep = prove_path(&renamed_path, &opts);
    assert!(
        rep.is_proved(),
        "alpha-renamed candidate must prove locally: verdict={:?} failures={:?}",
        rep.verdict(),
        rep.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
    let view = CandidateReleaseView::from_proved_module(rep.proved.as_ref().unwrap(), 64);
    let rec = reconcile_release_set(&baseline, &view, true);
    assert!(
        rec.authorized,
        "benign alpha-renaming `(a, b) -> (x, y)` with identical positional bindings MUST authorize: {:?}",
        rec.violations
    );
    assert_eq!(rec.local_verdict, ProveVerdict::Proved);
    assert!(rec.violations.is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn boss_r2_p0_1_float_narrow_overflow_must_be_refuted_and_block_release() {
    let dir = temp_dir("boss-r2-p0-1-f32-rel");
    let opts = strict_hybrid_cli_opts();

    let safe_src = r#"pub fn probe() -> i32 {
    let y = f32(1.5f64);
    return 7;
}

pub #spec probe {
    no_trap
}

pub fn main() -> i32 {
    return probe();
}
"#;
    let (_, _, baseline) =
        prove_and_persist_baseline(&dir, "probe_safe.zil", safe_src, "r2-p0-1-f32-v1");

    // Boss's exact Round-2 P0-1 counterexample: `f32(1.0e40f64)` traps at runtime!
    // Both StrictHybrid proof AND fixed-baseline release gate MUST reject it.
    let trap_src = r#"pub fn probe() -> i32 {
    let y = f32(1.0e40f64);
    return 7;
}

pub #spec probe {
    no_trap
}

pub fn main() -> i32 {
    return probe();
}
"#;
    let trap_path = dir.join("probe_trap.zil");
    write_file(&trap_path, trap_src);
    let rep_trap = prove_path(&trap_path, &opts);
    assert_eq!(
        rep_trap.policy_verdict(),
        Some(ProveVerdict::Refuted),
        "Boss P0-1 `f32(1.0e40f64)` MUST be Refuted under StrictHybrid, got {:?}",
        rep_trap.policy_verdict()
    );
    let view_trap = CandidateReleaseView::from_proved_module(rep_trap.proved.as_ref().unwrap(), 64);
    let rec_trap = reconcile_release_set(&baseline, &view_trap, true);
    assert!(
        !rec_trap.authorized,
        "Boss P0-1 `f32(1.0e40f64)` MUST NEVER be authorized by fixed release baseline!"
    );
    assert_eq!(rec_trap.local_verdict, ProveVerdict::Refuted);

    let _ = fs::remove_dir_all(&dir);
}

// ============================================================================
// Boss Round-3 P0-2: Capture-Avoiding Disjoint-Namespace Canonicalization &
// Explicit Baseline Encoding Version
// ============================================================================

#[test]
fn boss_r3_p0_2_quantifier_binder_named_like_param_encoding_must_block() {
    let dir = temp_dir("boss-r3-p0-2-quant-capture");
    let opts = strict_hybrid_cli_opts();

    // Test Boss's exact counterexample with binder named `__zil_param_0`, PLUS adversarial
    // binders literally matching the new namespaces `__zil_fp_0` and `__zil_qb_0`, PLUS a
    // regular binder `i`. Every single one MUST keep `result == a` (`__zil_fp_0`) disjoint
    // from `result == <binder>` (`__zil_qb_0`) and BLOCK the candidate returning 42!
    for (tag, binder) in [
        ("param_0", "__zil_param_0"),
        ("fp_0", "__zil_fp_0"),
        ("qb_0", "__zil_qb_0"),
        ("regular_i", "i"),
    ] {
        let orig_src = format!(
            r#"pub fn probe(a: i32) -> i32 {{
    return 7;
}}

pub #spec probe {{
    ensures exists {binder}: u8, result == 7 || result == a
}}

pub fn main() -> i32 {{
    return probe(9);
}}
"#
        );
        let cand_src = format!(
            r#"pub fn probe(a: i32) -> i32 {{
    return 42;
}}

pub #spec probe {{
    ensures exists {binder}: u8, result == 7 || result == {binder}
}}

pub fn main() -> i32 {{
    return probe(9);
}}
"#
        );

        let (_, _, baseline) = prove_and_persist_baseline(
            &dir,
            &format!("orig_{tag}.zil"),
            &orig_src,
            &format!("r3-p0-2-{tag}-v2"),
        );
        assert_eq!(
            baseline.binding_encoding_version,
            ReleaseBaseline::CURRENT_BINDING_ENCODING_VERSION
        );
        let base_pc = baseline.required_obligations[0]
            .public_contract
            .as_ref()
            .expect("baseline public_contract");
        assert!(
            base_pc
                .ensures_clauses
                .iter()
                .any(|c| c.contains("__zil_qb_0") && c.contains("__zil_fp_0")),
            "[{tag}] original ensures must bind quantifier to __zil_qb_0 and param `a` to __zil_fp_0: {:?}",
            base_pc.ensures_clauses
        );

        let cand_path = dir.join(format!("cand_{tag}.zil"));
        write_file(&cand_path, &cand_src);
        let rep_cand = prove_path(&cand_path, &opts);
        assert!(
            rep_cand.is_proved(),
            "[{tag}] candidate returning 42 proves locally with witness {binder}=42: verdict={:?} failures={:?}",
            rep_cand.verdict(),
            rep_cand.proved.as_ref().map(|p| &p.trust_ledger.failures)
        );
        let proved_cand = rep_cand.proved.as_ref().expect("proved candidate");
        let cand_baseline = ReleaseBaseline::from_proved_module(
            proved_cand,
            format!("r3-p0-2-{tag}-cand"),
            64,
            ProofPolicy::StrictHybrid,
        );
        assert_ne!(
            baseline.required_obligations[0].proposition_fp,
            cand_baseline.required_obligations[0].proposition_fp,
            "[{tag}] original and candidate proposition_fp MUST NOT collide!"
        );
        let cand_pc = cand_baseline.required_obligations[0]
            .public_contract
            .as_ref()
            .expect("candidate public_contract");
        assert!(
            cand_pc
                .ensures_clauses
                .iter()
                .any(|c| c.contains("__zil_qb_0") && !c.contains("__zil_fp_0")),
            "[{tag}] candidate ensures must reference bound __zil_qb_0, NOT param __zil_fp_0: {:?}",
            cand_pc.ensures_clauses
        );

        let view_cand = CandidateReleaseView::from_proved_module(proved_cand, 64);
        let rec = reconcile_release_set(&baseline, &view_cand, true);
        assert!(
            !rec.authorized,
            "[{tag}] Boss P0-2 quantifier binder capture counterexample MUST BLOCK release!"
        );
        assert_eq!(rec.local_verdict, ProveVerdict::Proved);
        assert!(
            rec.violations.iter().any(|v| matches!(
                v,
                ReleaseViolationKind::NeedsReview { .. }
                    | ReleaseViolationKind::IncompatibleContract { .. }
            )),
            "[{tag}] expected NeedsReview or IncompatibleContract, got: {:?}",
            rec.violations
        );
    }

    // Benign alpha-renaming of BOTH function parameter (`a` -> `x`) AND quantifier binder
    // (`i` -> `j`) preserves identical canonical clauses and MUST authorize!
    let orig_alpha_src = r#"pub fn probe(a: i32) -> i32 {
    return 7;
}

pub #spec probe {
    ensures exists i: u8, result == 7 || result == a
}

pub fn main() -> i32 {
    return probe(9);
}
"#;
    let renamed_alpha_src = r#"pub fn probe(x: i32) -> i32 {
    return 7;
}

pub #spec probe {
    ensures exists j: u8, result == 7 || result == x
}

pub fn main() -> i32 {
    return probe(9);
}
"#;
    let (_, _, baseline_alpha) =
        prove_and_persist_baseline(&dir, "alpha_orig.zil", orig_alpha_src, "r3-p0-2-alpha-v2");
    let renamed_path = dir.join("alpha_renamed.zil");
    write_file(&renamed_path, renamed_alpha_src);
    let rep_renamed = prove_path(&renamed_path, &opts);
    assert!(rep_renamed.is_proved());
    let view_renamed =
        CandidateReleaseView::from_proved_module(rep_renamed.proved.as_ref().unwrap(), 64);
    let rec_alpha = reconcile_release_set(&baseline_alpha, &view_renamed, true);
    assert!(
        rec_alpha.authorized,
        "benign param + quantifier binder alpha-renaming MUST authorize: {:?}",
        rec_alpha.violations
    );
    assert!(rec_alpha.violations.is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn boss_r3_p0_2_legacy_v1_baseline_reports_needs_review() {
    let dir = temp_dir("boss-r3-p0-2-legacy-v1");
    let opts = strict_hybrid_cli_opts();

    let src = r#"pub fn next(a: i32, b: i32) -> i32 {
    return a + 1;
}

pub #spec next {
    requires a < 2147483647
    no_trap
}

pub fn main() -> i32 {
    return next(7, 0);
}
"#;
    let path = dir.join("main.zil");
    write_file(&path, src);
    let rep = prove_path(&path, &opts);
    assert!(rep.is_proved());
    let proved = rep.proved.as_ref().expect("proved");
    let view = CandidateReleaseView::from_proved_module(proved, 64);

    // Construct a legacy v1 JSON baseline omitting `binding_encoding_version` and `target_visibility`,
    // with raw parameter name `a` in `requires_clauses` and a valid v1 `baseline_sha256`!
    let legacy_no_sha = r#"{
        "schema_version": 1,
        "baseline_id": "legacy-v1-audited",
        "baseline_sha256": null,
        "required_obligations": [{
            "id": "spec_clause::next::no_trap",
            "target": "next",
            "block_visibility": "public",
            "proposition_fp": "legacy_prop_fp",
            "precondition_fp": "legacy_pre_fp",
            "target_pointer_width": 64,
            "min_policy": "strict-hybrid",
            "allowed_assumptions": [],
            "require_non_vacuous": true,
            "public_contract": {
                "target": "next",
                "signature_fp": "spec_clause::no_trap::legacy_sig",
                "requires_clauses": ["(a < 2147483647)"],
                "ensures_clauses": [],
                "env_requires": [],
                "writes": [],
                "exits": [],
                "min_policy": "strict-hybrid",
                "assumptions": [],
                "model_domain_fp": "legacy_model",
                "quantifier_shape_fp": "legacy_quant"
            }
        }]
    }"#;
    let mut parsed_legacy =
        ReleaseBaseline::from_json(legacy_no_sha).expect("parse legacy v1 JSON");
    assert_eq!(parsed_legacy.binding_encoding_version, 1);
    let v1_sha = parsed_legacy.canonical_payload_sha256();
    parsed_legacy.baseline_sha256 = Some(v1_sha.clone());
    assert!(
        parsed_legacy.verify_integrity().is_ok(),
        "legacy v1 baseline integrity hash must verify cleanly"
    );

    // Re-serialize without `binding_encoding_version` (exact v1 disk format with real v1 hash).
    let legacy_with_sha = legacy_no_sha.replace(
        "\"baseline_sha256\": null",
        &format!("\"baseline_sha256\": \"{v1_sha}\""),
    );
    let reloaded_legacy =
        ReleaseBaseline::from_json(&legacy_with_sha).expect("reload v1 JSON with hash");
    assert_eq!(reloaded_legacy.binding_encoding_version, 1);
    assert!(reloaded_legacy.verify_integrity().is_ok());

    let rec = reconcile_release_set(&reloaded_legacy, &view, true);
    assert!(
        !rec.authorized,
        "legacy v1 baseline MUST NOT authorize without migration"
    );
    assert_eq!(rec.local_verdict, ProveVerdict::Proved);
    assert!(
        rec.violations.iter().any(|v| matches!(
            v,
            ReleaseViolationKind::NeedsReview { id, reasons }
                if id == "legacy-v1-audited"
                    && reasons.iter().any(|r| r.contains("legacy binding_encoding_version=1"))
        )),
        "expected NeedsReview for legacy v1 baseline, got: {:?}",
        rec.violations
    );
    assert!(
        !rec.violations
            .iter()
            .any(|v| matches!(v, ReleaseViolationKind::IncompatibleContract { .. })),
        "legacy v1 baseline must NOT emit bogus IncompatibleContract: {:?}",
        rec.violations
    );
    assert!(
        !rec.violations
            .iter()
            .any(|v| matches!(v, ReleaseViolationKind::BaselineIntegrityFailed { .. })),
        "untampered legacy v1 baseline must NOT emit BaselineIntegrityFailed: {:?}",
        rec.violations
    );

    let _ = fs::remove_dir_all(&dir);
}

// ============================================================================
// Boss Round-3 P0-3: Target Function Visibility (`pub fn` -> private `fn`)
// ============================================================================

#[test]
fn boss_r3_p0_3_fn_visibility_public_to_private_blocks_release_and_breaks_external_client() {
    let dir = temp_dir("boss-r3-p0-3-fn-vis");
    let opts = strict_hybrid_cli_opts();

    let api_path = dir.join("api.zil");
    let client_path = dir.join("client.zil");
    let client_src = r#"import api;

pub fn main() -> i32 {
    return api.pick(7, 42);
}
"#;
    write_file(&client_path, client_src);

    let build_and_run_client = |tag: &str| -> i32 {
        let exe = dir.join(format!("client-{tag}{}", std::env::consts::EXE_SUFFIX));
        let build_opts = CompileOptions {
            stop_after: Stage::Build,
            output: Some(exe.clone()),
            ..CompileOptions::default()
        };
        let rep = CompilationSession::new().compile_path(&client_path, &build_opts);
        assert_eq!(
            rep.status,
            ResultCategory::Success,
            "[{tag}] client.zil must compile cleanly: {:?}",
            rep.diagnostics
        );
        let out = Command::new(&exe)
            .output()
            .unwrap_or_else(|e| panic!("[{tag}] failed to execute {}: {e}", exe.display()));
        out.status
            .code()
            .expect("client process exited with status code")
    };

    // 1. Original: `pub fn pick(a: i32, b: i32) -> i32` + `pub #spec pick`.
    //    External client compiles & returns 7; baseline records both block & target Public;
    //    fixed release baseline authorizes!
    let orig_api = r#"pub fn pick(a: i32, b: i32) -> i32 {
    return a;
}

pub #spec pick {
    ensures result == a
}
"#;
    let (_, baseline_path, baseline) =
        prove_and_persist_baseline(&dir, "api.zil", orig_api, "r3-p0-3-api-v1");
    assert_eq!(
        baseline.required_obligations[0].block_visibility,
        BlockVisibility::Public
    );
    assert_eq!(
        baseline.required_obligations[0].target_visibility,
        BlockVisibility::Public
    );
    assert_eq!(
        baseline.required_obligations[0]
            .public_contract
            .as_ref()
            .expect("public_contract")
            .target_visibility,
        BlockVisibility::Public
    );
    assert_eq!(build_and_run_client("orig"), 7);

    let rep_orig = prove_path(&api_path, &opts);
    assert!(rep_orig.is_proved());
    let view_orig = CandidateReleaseView::from_proved_module(rep_orig.proved.as_ref().unwrap(), 64);
    let rec_orig = reconcile_release_set(&baseline, &view_orig, true);
    assert!(
        rec_orig.authorized,
        "unchanged pub fn + pub #spec MUST authorize: {:?}",
        rec_orig.violations
    );

    // 2. Benign param rename `pub fn pick(x: i32, y: i32)` + `pub #spec pick`:
    //    client compiles & returns 7; release gate authorizes!
    let renamed_api = r#"pub fn pick(x: i32, y: i32) -> i32 {
    return x;
}

pub #spec pick {
    ensures result == x
}
"#;
    write_file(&api_path, renamed_api);
    assert_eq!(build_and_run_client("renamed"), 7);
    let rep_renamed = prove_path(&api_path, &opts);
    assert!(rep_renamed.is_proved());
    let view_renamed =
        CandidateReleaseView::from_proved_module(rep_renamed.proved.as_ref().unwrap(), 64);
    let rec_renamed = reconcile_release_set(&baseline, &view_renamed, true);
    assert!(
        rec_renamed.authorized,
        "benign param rename on pub fn + pub #spec MUST authorize: {:?}",
        rec_renamed.violations
    );

    // 3. Remove `pub` from `#spec` ONLY (keeping `pub fn pick`):
    //    client still compiles & returns 7, release gate BLOCKS with VisibilityReduced!
    let spec_hidden_api = r#"pub fn pick(a: i32, b: i32) -> i32 {
    return a;
}

#spec pick {
    ensures result == a
}
"#;
    write_file(&api_path, spec_hidden_api);
    assert_eq!(build_and_run_client("spec-hidden"), 7);
    let rep_spec_hidden = prove_path(&api_path, &opts);
    assert!(rep_spec_hidden.is_proved());
    let view_spec_hidden =
        CandidateReleaseView::from_proved_module(rep_spec_hidden.proved.as_ref().unwrap(), 64);
    let rec_spec_hidden = reconcile_release_set(&baseline, &view_spec_hidden, true);
    assert!(!rec_spec_hidden.authorized);
    assert_eq!(rec_spec_hidden.local_verdict, ProveVerdict::Proved);
    assert!(
        rec_spec_hidden.violations.iter().any(|v| matches!(
            v,
            ReleaseViolationKind::VisibilityReduced {
                required: BlockVisibility::Public,
                actual: BlockVisibility::Private,
                ..
            }
        )),
        "expected VisibilityReduced when hiding #spec, got: {:?}",
        rec_spec_hidden.violations
    );

    // 4. Boss's exact P0-3 counterexample: remove `pub` from `fn pick` ONLY while keeping
    //    `pub #spec pick` unchanged!
    //    - External client `client.zil` fails compilation with `E-VISIBILITY`!
    //    - `api.zil` still proves locally (`Proved`)!
    //    - Fixed release baseline BLOCKS with `TargetVisibilityReduced`!
    let fn_private_api = r#"fn pick(a: i32, b: i32) -> i32 {
    return a;
}

pub #spec pick {
    ensures result == a
}
"#;
    write_file(&api_path, fn_private_api);
    let check_opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let client_rep = CompilationSession::new().compile_path(&client_path, &check_opts);
    assert_eq!(
        client_rep.status,
        ResultCategory::SafeReject,
        "external client calling private `api.pick` MUST fail compilation: {:?}",
        client_rep.diagnostics
    );
    assert!(
        client_rep
            .diagnostics
            .iter()
            .any(|d| d.code == "E-VISIBILITY"),
        "expected E-VISIBILITY diagnostic for private `api.pick`, got: {:?}",
        client_rep.diagnostics
    );

    let rep_fn_priv = prove_path(&api_path, &opts);
    assert!(
        rep_fn_priv.is_proved(),
        "private `fn pick` with `pub #spec pick` still proves locally: verdict={:?} failures={:?}",
        rep_fn_priv.verdict(),
        rep_fn_priv
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.failures)
    );
    let view_fn_priv =
        CandidateReleaseView::from_proved_module(rep_fn_priv.proved.as_ref().unwrap(), 64);
    let rec_fn_priv = reconcile_release_set(&baseline, &view_fn_priv, true);
    assert!(
        !rec_fn_priv.authorized,
        "Boss P0-3: narrowing `pub fn pick` -> private `fn pick` MUST BLOCK release!"
    );
    assert_eq!(rec_fn_priv.local_verdict, ProveVerdict::Proved);
    assert!(
        rec_fn_priv.violations.iter().any(|v| matches!(
            v,
            ReleaseViolationKind::TargetVisibilityReduced {
                target,
                required: BlockVisibility::Public,
                actual: BlockVisibility::Private,
                ..
            } if target == "pick"
        )),
        "expected TargetVisibilityReduced for `pick`, got: {:?}",
        rec_fn_priv.violations
    );

    // Also verify baseline tampering (changing target_visibility public -> private in baseline JSON)
    // is caught by `verify_baseline_unchanged`.
    let reviewed_bytes = fs::read(&baseline_path).expect("read baseline");
    let mut tampered = baseline.clone();
    tampered.required_obligations[0].target_visibility = BlockVisibility::Private;
    tampered = tampered.with_integrity_hash();
    assert!(matches!(
        verify_baseline_unchanged(&reviewed_bytes, &tampered.to_json().into_bytes()),
        Err(ReleaseViolationKind::BaselineTampered { ref reason })
            if reason.contains("downgraded target_visibility")
    ));

    // 5. Private `fn internal` + private `#spec internal`: proves locally (`Proved`) AND
    //    private-to-private baseline stays authorized (`authorized == true`)!
    let priv_src = r#"fn internal(a: i32) -> i32 {
    return a;
}

#spec internal {
    ensures result == a
}

pub fn main() -> i32 {
    return internal(5);
}
"#;
    let (priv_path, _, priv_baseline) =
        prove_and_persist_baseline(&dir, "internal.zil", priv_src, "r3-p0-3-priv-v1");
    assert_eq!(
        priv_baseline.required_obligations[0].block_visibility,
        BlockVisibility::Private
    );
    assert_eq!(
        priv_baseline.required_obligations[0].target_visibility,
        BlockVisibility::Private
    );
    let rep_priv = prove_path(&priv_path, &opts);
    assert!(rep_priv.is_proved());
    let view_priv = CandidateReleaseView::from_proved_module(rep_priv.proved.as_ref().unwrap(), 64);
    let rec_priv = reconcile_release_set(&priv_baseline, &view_priv, true);
    assert!(
        rec_priv.authorized,
        "private fn + private #spec matched against private baseline MUST stay authorized: {:?}",
        rec_priv.violations
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn boss_r3_p0_1_edgefloat_helper_release_gate_must_block() {
    let dir = temp_dir("boss-r3-p0-1-edgefloat");
    let opts = strict_hybrid_cli_opts();

    let orig_src = r#"pub fn helper() -> i32 {
    let y = f32(1.0f64);
    return 7;
}

pub fn f() -> i32 {
    return 7;
}

pub #spec f {
    ensures result == helper()
}

pub fn main() -> i32 {
    return helper();
}
"#;
    let (_, _, baseline) =
        prove_and_persist_baseline(&dir, "edgefloat_orig.zil", orig_src, "r3-edgefloat-v1");

    // Boss's exact Round-3 P0-1 counterexample: mutate ONLY `1.0f64 -> 1.0e40f64` inside
    // `helper()`, which traps at runtime. Both strict proof AND fixed-baseline release gate
    // MUST reject it!
    let changed_src = r#"pub fn helper() -> i32 {
    let y = f32(1.0e40f64);
    return 7;
}

pub fn f() -> i32 {
    return 7;
}

pub #spec f {
    ensures result == helper()
}

pub fn main() -> i32 {
    return helper();
}
"#;
    let changed_path = dir.join("edgefloat_changed.zil");
    write_file(&changed_path, changed_src);
    let rep_changed = prove_path(&changed_path, &opts);
    assert_eq!(
        rep_changed.policy_verdict(),
        Some(ProveVerdict::Refuted),
        "Boss R3 P0-1 edgefloat-changed MUST be Refuted, got {:?}",
        rep_changed.policy_verdict()
    );
    let view_changed =
        CandidateReleaseView::from_proved_module(rep_changed.proved.as_ref().unwrap(), 64);
    let rec_changed = reconcile_release_set(&baseline, &view_changed, true);
    assert!(
        !rec_changed.authorized,
        "Boss R3 P0-1 edgefloat-changed MUST NEVER be authorized by fixed release baseline!"
    );
    assert_eq!(rec_changed.local_verdict, ProveVerdict::Refuted);

    let _ = fs::remove_dir_all(&dir);
}

// ============================================================================
// Boss Round-4 P0-1: Complete Fine-Grained Transitive Semantic Dependency
// Closure for Public Contracts in the Release Gate
// ============================================================================

#[test]
fn boss_r4_p0_1_contract_helper_pre_and_post_changes_must_trigger_needs_review() {
    let dir = temp_dir("boss-r4-p0-1-pre-post");
    let opts = strict_hybrid_cli_opts();

    // 1. Boss's exact counterexample: `valid(x)` used in `requires valid(x)` of `pub #spec target`.
    let orig_src = r#"pub fn valid(x: i32) -> bool {
    return x < 2147483647;
}

pub fn target(x: i32) -> i32 {
    return x + 1;
}

pub #spec target {
    requires valid(x)
    no_trap
}

pub fn main() -> i32 {
    let r = target(2147483646);
    if r == 2147483647 {
        return 0;
    }
    return 1;
}
"#;
    let (orig_path, _, baseline) =
        prove_and_persist_baseline(&dir, "boss_orig.zil", orig_src, "r4-p0-1-boss-orig");

    // Verify native execution of original `target(2147483646)` returns cleanly (exit 0).
    let orig_exe = dir.join(format!("boss-orig{}", std::env::consts::EXE_SUFFIX));
    let build_orig = CompilationSession::new().compile_path(
        &orig_path,
        &CompileOptions {
            stop_after: Stage::Build,
            output: Some(orig_exe.clone()),
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        build_orig.status,
        ResultCategory::Success,
        "orig build failed: {:?}",
        build_orig.diagnostics
    );
    let orig_out = Command::new(&orig_exe).output().expect("run orig exe");
    assert!(
        orig_out.status.success(),
        "original target(2147483646) must return cleanly, got {:?}",
        orig_out.status
    );

    // 1a. Simultaneous mutation of `valid(x)` (`< 2147483646`) AND `target(x)` (`x + 2`):
    //     - Same caller `target(2147483646)` TRAPS at runtime!
    //     - Candidate proves locally (`ProveVerdict::Proved`)!
    //     - Fixed release baseline MUST block (`authorized == false`) with `NeedsReview`!
    let both_mutated_src = r#"pub fn valid(x: i32) -> bool {
    return x < 2147483646;
}

pub fn target(x: i32) -> i32 {
    return x + 2;
}

pub #spec target {
    requires valid(x)
    no_trap
}

pub fn main() -> i32 {
    let r = target(2147483646);
    if r == 2147483647 {
        return 0;
    }
    return 1;
}
"#;
    let both_path = dir.join("boss_both_mutated.zil");
    write_file(&both_path, both_mutated_src);

    let both_exe = dir.join(format!("boss-both{}", std::env::consts::EXE_SUFFIX));
    let build_both = CompilationSession::new().compile_path(
        &both_path,
        &CompileOptions {
            stop_after: Stage::Build,
            output: Some(both_exe.clone()),
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        build_both.status,
        ResultCategory::Success,
        "candidate build failed: {:?}",
        build_both.diagnostics
    );
    let both_out = Command::new(&both_exe).output().expect("run candidate exe");
    assert!(
        !both_out.status.success(),
        "candidate target(2147483646) MUST trap on overflow at runtime!"
    );

    let rep_both = prove_path(&both_path, &opts);
    assert!(
        rep_both.is_proved(),
        "Boss R4 P0-1 candidate should still prove locally: verdict={:?} failures={:?}",
        rep_both.verdict(),
        rep_both.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
    let view_both = CandidateReleaseView::from_proved_module(rep_both.proved.as_ref().unwrap(), 64);
    let rec_both = reconcile_release_set(&baseline, &view_both, true);
    assert!(
        !rec_both.authorized,
        "Boss R4 P0-1: mutating valid(x) + target(x) MUST NOT authorize!"
    );
    assert_eq!(rec_both.local_verdict, ProveVerdict::Proved);
    assert!(
        rec_both
            .violations
            .iter()
            .any(|v| matches!(v, ReleaseViolationKind::NeedsReview { .. })),
        "expected NeedsReview for Boss R4 P0-1 counterexample, got: {:?}",
        rec_both.violations
    );

    // 1b. Mutate ONLY `valid(x)` (keeping `target(x)` identical `return x + 1;`):
    //     Locally `Proved`, release gate MUST return `authorized == false` (`NeedsReview`)!
    let helper_only_src = r#"pub fn valid(x: i32) -> bool {
    return x < 2147483646;
}

pub fn target(x: i32) -> i32 {
    return x + 1;
}

pub #spec target {
    requires valid(x)
    no_trap
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let helper_only_path = dir.join("boss_helper_only.zil");
    write_file(&helper_only_path, helper_only_src);
    let rep_ho = prove_path(&helper_only_path, &opts);
    assert!(rep_ho.is_proved());
    let view_ho = CandidateReleaseView::from_proved_module(rep_ho.proved.as_ref().unwrap(), 64);
    let rec_ho = reconcile_release_set(&baseline, &view_ho, true);
    assert!(
        !rec_ho.authorized,
        "mutating ONLY requires-helper valid(x) MUST block release!"
    );
    assert_eq!(rec_ho.local_verdict, ProveVerdict::Proved);
    assert!(
        rec_ho
            .violations
            .iter()
            .any(|v| matches!(v, ReleaseViolationKind::NeedsReview { .. })),
        "expected NeedsReview when only valid(x) changed, got: {:?}",
        rec_ho.violations
    );

    // 2. Helper called in `ensures result == compute(x)`:
    //    Mutate `compute(x)` from `x + 1` to `x + 2` (and `target` to match).
    //    Locally `Proved`, release gate MUST return `authorized == false` (`NeedsReview`)!
    let post_orig_src = r#"pub fn compute(x: i32) -> i32 {
    return x + 1;
}

pub fn target(x: i32) -> i32 {
    return x + 1;
}

pub #spec target {
    requires 0 <= x && x < 1000
    ensures result == compute(x)
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let (_, _, post_baseline) = prove_and_persist_baseline(
        &dir,
        "post_helper_orig.zil",
        post_orig_src,
        "r4-p0-1-post-orig",
    );

    let post_changed_src = r#"pub fn compute(x: i32) -> i32 {
    return x + 2;
}

pub fn target(x: i32) -> i32 {
    return x + 2;
}

pub #spec target {
    requires 0 <= x && x < 1000
    ensures result == compute(x)
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let post_changed_path = dir.join("post_helper_changed.zil");
    write_file(&post_changed_path, post_changed_src);
    let rep_post = prove_path(&post_changed_path, &opts);
    assert!(
        rep_post.is_proved(),
        "post helper candidate must prove locally: {:?}",
        rep_post.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
    let view_post = CandidateReleaseView::from_proved_module(rep_post.proved.as_ref().unwrap(), 64);
    let rec_post = reconcile_release_set(&post_baseline, &view_post, true);
    assert!(
        !rec_post.authorized,
        "mutating ensures-helper compute(x) MUST block release!"
    );
    assert_eq!(rec_post.local_verdict, ProveVerdict::Proved);
    assert!(
        rec_post
            .violations
            .iter()
            .any(|v| matches!(v, ReleaseViolationKind::NeedsReview { .. })),
        "expected NeedsReview when ensures-helper changed, got: {:?}",
        rec_post.violations
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn boss_r4_p0_1_transitive_indirect_model_method_and_sig_deps() {
    let dir = temp_dir("boss-r4-p0-1-transitive");
    let opts = strict_hybrid_cli_opts();

    // 1a. End-to-end indirect transitive dependency:
    //     `target` spec -> `#model fn m_valid(x)` -> ordinary `pub fn bound_ok(x)`.
    //     Mutate ONLY `bound_ok(x)` -> locally `Proved`, release gate `authorized == false` (`NeedsReview`)!
    let trans_orig_src = r#"pub fn bound_ok(x: i32) -> bool {
    return x < 2147483647;
}

#model fn m_valid(x: i32) -> bool {
    bound_ok(x)
}

pub fn target(x: i32) -> i32 {
    return x + 1;
}

pub #spec target {
    requires m_valid(x)
    no_trap
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let (_, _, trans_baseline) =
        prove_and_persist_baseline(&dir, "trans_orig.zil", trans_orig_src, "r4-p0-1-trans");

    let trans_mut_src = r#"pub fn bound_ok(x: i32) -> bool {
    return x < 2147483646;
}

#model fn m_valid(x: i32) -> bool {
    bound_ok(x)
}

pub fn target(x: i32) -> i32 {
    return x + 1;
}

pub #spec target {
    requires m_valid(x)
    no_trap
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let trans_mut_path = dir.join("trans_mut.zil");
    write_file(&trans_mut_path, trans_mut_src);
    let rep_trans = prove_path(&trans_mut_path, &opts);
    assert!(
        rep_trans.is_proved(),
        "transitive helper candidate must prove locally: {:?}",
        rep_trans.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
    let view_trans =
        CandidateReleaseView::from_proved_module(rep_trans.proved.as_ref().unwrap(), 64);
    let rec_trans = reconcile_release_set(&trans_baseline, &view_trans, true);
    assert!(
        !rec_trans.authorized,
        "mutating indirect transitive callee bound_ok(x) MUST block release!"
    );
    assert_eq!(rec_trans.local_verdict, ProveVerdict::Proved);
    assert!(
        rec_trans
            .violations
            .iter()
            .any(|v| matches!(v, ReleaseViolationKind::NeedsReview { .. })),
        "expected NeedsReview for indirect transitive callee change, got: {:?}",
        rec_trans.violations
    );

    // 1b. Direct Body-IR transitive call chain `target` spec -> ordinary `valid(x)` -> ordinary `bound_ok(x)`:
    //     verify `attach_ir_signatures_and_deps` follows `Callee::Direct` inside `valid(x)` so
    //     mutating ONLY `bound_ok(x)` changes `target`'s `model_domain_fp` while an unrelated
    //     function edit leaves `target`'s `model_domain_fp` unchanged!
    let ir_chain_orig = r#"pub fn unrelated(z: i32) -> i32 {
    return z + 1;
}

pub fn bound_ok(x: i32) -> bool {
    return x < 2147483647;
}

pub fn valid(x: i32) -> bool {
    return bound_ok(x);
}

pub fn target(x: i32) -> i32 {
    return x + 1;
}

pub #spec target {
    requires valid(x)
    no_trap
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let ir_chain_mut = ir_chain_orig.replace("2147483647", "2147483646");
    let ir_chain_unrel = ir_chain_orig.replace("return z + 1;", "return z + 99;");
    let p_ir_orig = dir.join("ir_chain_orig.zil");
    let p_ir_mut = dir.join("ir_chain_mut.zil");
    let p_ir_unrel = dir.join("ir_chain_unrel.zil");
    write_file(&p_ir_orig, ir_chain_orig);
    write_file(&p_ir_mut, &ir_chain_mut);
    write_file(&p_ir_unrel, &ir_chain_unrel);
    let fp_ir_orig = prove_path(&p_ir_orig, &opts)
        .proved
        .expect("ir_chain_orig proved module")
        .obligation_meta["spec_clause::target::no_trap"]
        .model_domain_fp
        .clone();
    let fp_ir_mut = prove_path(&p_ir_mut, &opts)
        .proved
        .expect("ir_chain_mut proved module")
        .obligation_meta["spec_clause::target::no_trap"]
        .model_domain_fp
        .clone();
    let fp_ir_unrel = prove_path(&p_ir_unrel, &opts)
        .proved
        .expect("ir_chain_unrel proved module")
        .obligation_meta["spec_clause::target::no_trap"]
        .model_domain_fp
        .clone();
    assert_ne!(
        fp_ir_orig, fp_ir_mut,
        "BFS transitive closure over Body IR Callee::Direct MUST detect changes to bound_ok(x) called by valid(x)"
    );
    assert_eq!(
        fp_ir_orig, fp_ir_unrel,
        "mutating unrelated(z) MUST NOT change target's transitive IR contract dependency fingerprint"
    );

    // 2. Transitive `#model fn` chain (`m_outer` -> `m_inner`) changed -> locally `Proved`, release gate `NeedsReview`!
    let model_orig_src = r#"#model fn m_inner(x: i32) -> bool {
    x < 2147483647
}

#model fn m_outer(x: i32) -> bool {
    m_inner(x)
}

pub fn target(x: i32) -> i32 {
    return x + 1;
}

pub #spec target {
    requires m_outer(x)
    no_trap
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let (_, _, model_baseline) =
        prove_and_persist_baseline(&dir, "model_orig.zil", model_orig_src, "r4-p0-1-model");

    let model_mut_src = r#"#model fn m_inner(x: i32) -> bool {
    x < 2147483646
}

#model fn m_outer(x: i32) -> bool {
    m_inner(x)
}

pub fn target(x: i32) -> i32 {
    return x + 1;
}

pub #spec target {
    requires m_outer(x)
    no_trap
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let model_mut_path = dir.join("model_mut.zil");
    write_file(&model_mut_path, model_mut_src);
    let rep_model = prove_path(&model_mut_path, &opts);
    assert!(
        rep_model.is_proved(),
        "model candidate must prove locally: {:?}",
        rep_model.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
    let view_model =
        CandidateReleaseView::from_proved_module(rep_model.proved.as_ref().unwrap(), 64);
    let rec_model = reconcile_release_set(&model_baseline, &view_model, true);
    assert!(
        !rec_model.authorized,
        "mutating referenced #model fn MUST block release!"
    );
    assert_eq!(rec_model.local_verdict, ProveVerdict::Proved);
    assert!(
        rec_model
            .violations
            .iter()
            .any(|v| matches!(v, ReleaseViolationKind::NeedsReview { .. })),
        "expected NeedsReview when referenced #model fn changed, got: {:?}",
        rec_model.violations
    );

    // 3. Referenced method `s.is_ok()` changed -> locally `Proved`, release gate `NeedsReview`!
    let method_orig_src = r#"pub struct Boxed {
    pub v: i32,
}

impl Boxed {
    pub fn is_ok(self^) -> bool {
        return self.v < 2147483647;
    }
}

pub fn target(s: Boxed^) -> i32 {
    return s.v + 1;
}

pub #spec target {
    requires s.is_ok()
    no_trap
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let (_, _, method_baseline) =
        prove_and_persist_baseline(&dir, "method_orig.zil", method_orig_src, "r4-p0-1-method");

    let method_mut_src = r#"pub struct Boxed {
    pub v: i32,
}

impl Boxed {
    pub fn is_ok(self^) -> bool {
        return self.v < 2147483646;
    }
}

pub fn target(s: Boxed^) -> i32 {
    return s.v + 1;
}

pub #spec target {
    requires s.is_ok()
    no_trap
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let method_mut_path = dir.join("method_mut.zil");
    write_file(&method_mut_path, method_mut_src);
    let rep_method = prove_path(&method_mut_path, &opts);
    assert!(
        rep_method.is_proved(),
        "method candidate must prove locally: {:?}",
        rep_method.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
    let view_method =
        CandidateReleaseView::from_proved_module(rep_method.proved.as_ref().unwrap(), 64);
    let rec_method = reconcile_release_set(&method_baseline, &view_method, true);
    assert!(
        !rec_method.authorized,
        "mutating referenced method s.is_ok() MUST block release!"
    );
    assert_eq!(rec_method.local_verdict, ProveVerdict::Proved);
    assert!(
        rec_method
            .violations
            .iter()
            .any(|v| matches!(v, ReleaseViolationKind::NeedsReview { .. })),
        "expected NeedsReview when referenced method s.is_ok() changed, got: {:?}",
        rec_method.violations
    );

    // 4. Referenced helper's signature changed (`valid(x: i32) -> bool` -> `valid(x: i64) -> bool`):
    //    MUST be blocked (either locally or by the release gate)!
    let sig_orig_src = r#"pub fn valid(x: i32) -> bool {
    return x < 2147483647;
}

pub fn target(x: i32) -> i32 {
    return x + 1;
}

pub #spec target {
    requires valid(x)
    no_trap
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let (_, _, sig_baseline) =
        prove_and_persist_baseline(&dir, "sig_orig.zil", sig_orig_src, "r4-p0-1-sig");

    let sig_mut_src = r#"pub fn valid(x: i64) -> bool {
    return x < 2147483647;
}

pub fn target(x: i32) -> i32 {
    return x + 1;
}

pub #spec target {
    requires valid(x as i64)
    no_trap
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let sig_mut_path = dir.join("sig_mut.zil");
    write_file(&sig_mut_path, sig_mut_src);
    let rep_sig = prove_path(&sig_mut_path, &opts);
    if let Some(proved_sig) = rep_sig.proved.as_ref() {
        let view_sig = CandidateReleaseView::from_proved_module(proved_sig, 64);
        let rec_sig = reconcile_release_set(&sig_baseline, &view_sig, true);
        assert!(
            !rec_sig.authorized,
            "changing helper signature valid(i32) -> valid(i64) MUST NOT authorize!"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn boss_r4_p0_1_unrelated_and_equivalent_edits_still_authorize() {
    let dir = temp_dir("boss-r4-p0-1-unrelated-equiv");
    let opts = strict_hybrid_cli_opts();

    let orig_src = r#"#model fn unused_model(a: i32) -> bool {
    a > 0
}

pub struct OtherBox {
    pub k: i32,
}

impl OtherBox {
    pub fn is_ok(self^) -> bool {
        return self.k > 0;
    }
}

pub fn other_fn(a: i32) -> i32 {
    return a + 10;
}

pub fn valid(x: i32) -> bool {
    let ok = x < 2147483647;
    return ok;
}

pub fn target(x: i32) -> i32 {
    return x + 1;
}

pub #spec target {
    requires valid(x)
    no_trap
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let (_, _, baseline) =
        prove_and_persist_baseline(&dir, "equiv_orig.zil", orig_src, "r4-p0-1-equiv");
    let orig_deps_fp = baseline.required_obligations[0]
        .contract_deps_fp
        .clone()
        .expect("v3 baseline must record contract_deps_fp");

    // 1. Mutate UNRELATED `other_fn`, UNRELATED `#model fn unused_model`, UNRELATED `OtherBox.is_ok`,
    //    AND insert a brand-new unrelated function `brand_new_unrelated()` in the SAME file!
    //    `target`'s `contract_deps_fp` MUST remain BIT-FOR-BIT IDENTICAL and release MUST authorize!
    let unrelated_mut_src = r#"#model fn unused_model(a: i32) -> bool {
    a > 999
}

pub struct OtherBox {
    pub k: i32,
}

impl OtherBox {
    pub fn is_ok(self^) -> bool {
        return self.k > 999;
    }
}

pub fn brand_new_unrelated(z: i32) -> i32 {
    return z;
}

pub fn other_fn(a: i32) -> i32 {
    return a + 42;
}

pub fn valid(x: i32) -> bool {
    let ok = x < 2147483647;
    return ok;
}

pub fn target(x: i32) -> i32 {
    return x + 1;
}

pub #spec target {
    requires valid(x)
    no_trap
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let unrel_path = dir.join("equiv_unrelated.zil");
    write_file(&unrel_path, unrelated_mut_src);
    let rep_unrel = prove_path(&unrel_path, &opts);
    assert!(rep_unrel.is_proved());
    let view_unrel =
        CandidateReleaseView::from_proved_module(rep_unrel.proved.as_ref().unwrap(), 64);
    let unrel_deps_fp = view_unrel
        .entries
        .iter()
        .find(|e| e.id == baseline.required_obligations[0].id)
        .and_then(|e| e.contract_deps_fp.clone())
        .expect("candidate contract_deps_fp");
    assert_eq!(
        unrel_deps_fp, orig_deps_fp,
        "unrelated fn/model/method edits MUST NOT perturb target's contract_deps_fp (zero whole-repo hashing!)"
    );
    let rec_unrel = reconcile_release_set(&baseline, &view_unrel, true);
    assert!(
        rec_unrel.authorized,
        "unrelated fn/model/method edits MUST STILL authorize: {:?}",
        rec_unrel.violations
    );

    // 2. Alpha-rename parameter & local inside `valid(x)` -> `valid(val)` (`ok` -> `res`):
    //    `target`'s `contract_deps_fp` MUST remain IDENTICAL and release MUST authorize!
    let alpha_helper_src = r#"#model fn unused_model(a: i32) -> bool {
    a > 0
}

pub struct OtherBox {
    pub k: i32,
}

impl OtherBox {
    pub fn is_ok(self^) -> bool {
        return self.k > 0;
    }
}

pub fn other_fn(a: i32) -> i32 {
    return a + 10;
}

pub fn valid(val: i32) -> bool {
    let res = val < 2147483647;
    return res;
}

pub fn target(x: i32) -> i32 {
    return x + 1;
}

pub #spec target {
    requires valid(x)
    no_trap
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let alpha_path = dir.join("equiv_alpha_helper.zil");
    write_file(&alpha_path, alpha_helper_src);
    let rep_alpha = prove_path(&alpha_path, &opts);
    assert!(rep_alpha.is_proved());
    let view_alpha =
        CandidateReleaseView::from_proved_module(rep_alpha.proved.as_ref().unwrap(), 64);
    let alpha_deps_fp = view_alpha
        .entries
        .iter()
        .find(|e| e.id == baseline.required_obligations[0].id)
        .and_then(|e| e.contract_deps_fp.clone())
        .expect("candidate contract_deps_fp");
    assert_eq!(
        alpha_deps_fp, orig_deps_fp,
        "alpha-renaming parameter/local inside helper valid(x) -> valid(val) MUST preserve contract_deps_fp"
    );
    let rec_alpha = reconcile_release_set(&baseline, &view_alpha, true);
    assert!(
        rec_alpha.authorized,
        "alpha-renaming helper valid(x) -> valid(val) MUST STILL authorize: {:?}",
        rec_alpha.violations
    );

    // 3. Semantically equivalent rewrite of `target`'s OWN body (`return x + 1;` -> `let t = x + 1; return t;`)
    //    with `valid(x)` unchanged -> `target` is NOT in its own contract deps, so release MUST authorize!
    let target_body_equiv_src = r#"#model fn unused_model(a: i32) -> bool {
    a > 0
}

pub struct OtherBox {
    pub k: i32,
}

impl OtherBox {
    pub fn is_ok(self^) -> bool {
        return self.k > 0;
    }
}

pub fn other_fn(a: i32) -> i32 {
    return a + 10;
}

pub fn valid(x: i32) -> bool {
    let ok = x < 2147483647;
    return ok;
}

pub fn target(x: i32) -> i32 {
    let t = x + 1;
    return t;
}

pub #spec target {
    requires valid(x)
    no_trap
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let body_path = dir.join("equiv_target_body.zil");
    write_file(&body_path, target_body_equiv_src);
    let rep_body = prove_path(&body_path, &opts);
    assert!(rep_body.is_proved());
    let view_body = CandidateReleaseView::from_proved_module(rep_body.proved.as_ref().unwrap(), 64);
    let body_deps_fp = view_body
        .entries
        .iter()
        .find(|e| e.id == baseline.required_obligations[0].id)
        .and_then(|e| e.contract_deps_fp.clone())
        .expect("candidate contract_deps_fp");
    assert_eq!(
        body_deps_fp, orig_deps_fp,
        "rewriting target's own body while valid(x) is unchanged MUST preserve contract_deps_fp"
    );
    let rec_body = reconcile_release_set(&baseline, &view_body, true);
    assert!(
        rec_body.authorized,
        "semantically equivalent rewrite of target's own body MUST STILL authorize: {:?}",
        rec_body.violations
    );

    let _ = fs::remove_dir_all(&dir);
}

// ============================================================================
// Boss 10-Domain Audit: P0-2 Unified `result` Binding Identity, P0-3 Spec-Local `let`,
// P0-A `S::valid` Method Dependency, and P0-4 `#law`/Model Alpha-Rename/Spec Reorder
// ============================================================================

#[test]
fn boss_10d_p0_2_unified_result_binding_identity_e2e() {
    let dir = temp_dir("boss-10d-p0-2-result");
    let opts = strict_hybrid_cli_opts();

    // Counterexample A1: Entry parameter named `result` swapped position in `ensures result == old(result)`.
    let orig_a1 = r#"pub fn f(result: i32, x: i32) -> i32 {
    return result;
}

pub #spec f {
    ensures result == old(result)
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let (_, _, base_a1) = prove_and_persist_baseline(&dir, "a1_orig.zil", orig_a1, "10d-p0-2-a1");
    let base_a1_pc = base_a1.required_obligations[0]
        .public_contract
        .as_ref()
        .expect("a1 public_contract");
    assert_eq!(
        base_a1_pc.ensures_clauses,
        vec!["(result == old(__zil_fp_0))".to_owned()],
        "original f(result, x) must canonicalize old(result) to old(__zil_fp_0)"
    );

    let swap_a1 = r#"pub fn f(x: i32, result: i32) -> i32 {
    return result;
}

pub #spec f {
    ensures result == old(result)
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let swap_a1_path = dir.join("a1_swap.zil");
    write_file(&swap_a1_path, swap_a1);
    let rep_swap_a1 = prove_path(&swap_a1_path, &opts);
    assert!(
        rep_swap_a1.is_proved(),
        "swapped f(x, result) must prove locally: {:?}",
        rep_swap_a1
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.failures)
    );
    let view_swap_a1 =
        CandidateReleaseView::from_proved_module(rep_swap_a1.proved.as_ref().unwrap(), 64);
    let swap_a1_pc = view_swap_a1.entries[0]
        .public_contract
        .as_ref()
        .expect("swapped a1 public_contract");
    assert_eq!(
        swap_a1_pc.ensures_clauses,
        vec!["(result == old(__zil_fp_1))".to_owned()],
        "swapped f(x, result) must canonicalize old(result) to old(__zil_fp_1)"
    );
    let rec_swap_a1 = reconcile_release_set(&base_a1, &view_swap_a1, true);
    assert!(
        !rec_swap_a1.authorized,
        "P0-2 Counterexample A1: swapping (result, x) -> (x, result) MUST block release!"
    );

    // Counterexample A2: Entry parameter named `result` swapped position in `requires result < MAX; no_trap`.
    let orig_a2 = r#"pub fn f(result: i32, x: i32) -> i32 {
    return result + 1;
}

pub #spec f {
    requires result < 2147483647
    no_trap
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let (_, _, base_a2) = prove_and_persist_baseline(&dir, "a2_orig.zil", orig_a2, "10d-p0-2-a2");
    let base_a2_pc = base_a2.required_obligations[0]
        .public_contract
        .as_ref()
        .expect("a2 public_contract");
    assert_eq!(
        base_a2_pc.requires_clauses,
        vec!["(__zil_fp_0 < 2147483647)".to_owned()],
        "requires `result < MAX` on f(result, x) must resolve `result` to __zil_fp_0"
    );

    let swap_a2 = r#"pub fn f(x: i32, result: i32) -> i32 {
    return result + 1;
}

pub #spec f {
    requires result < 2147483647
    no_trap
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let swap_a2_path = dir.join("a2_swap.zil");
    write_file(&swap_a2_path, swap_a2);
    let rep_swap_a2 = prove_path(&swap_a2_path, &opts);
    assert!(
        rep_swap_a2.is_proved(),
        "swapped a2 must prove locally: {:?}",
        rep_swap_a2
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.failures)
    );
    let view_swap_a2 =
        CandidateReleaseView::from_proved_module(rep_swap_a2.proved.as_ref().unwrap(), 64);
    let rec_swap_a2 = reconcile_release_set(&base_a2, &view_swap_a2, true);
    assert!(
        !rec_swap_a2.authorized,
        "P0-2 Counterexample A2: swapping (result, x) -> (x, result) in requires MUST block release!"
    );
    assert!(
        rec_swap_a2
            .violations
            .iter()
            .any(|v| matches!(v, ReleaseViolationKind::IncompatibleContract { .. })),
        "expected IncompatibleContract when requires shifts from __zil_fp_0 to __zil_fp_1, got: {:?}",
        rec_swap_a2.violations
    );

    // Benign alpha-rename of entry parameter `result -> a`, `x -> b` MUST still authorize!
    let alpha_a2 = r#"pub fn f(a: i32, b: i32) -> i32 {
    return a + 1;
}

pub #spec f {
    requires a < 2147483647
    no_trap
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let alpha_a2_path = dir.join("a2_alpha.zil");
    write_file(&alpha_a2_path, alpha_a2);
    let rep_alpha_a2 = prove_path(&alpha_a2_path, &opts);
    assert!(rep_alpha_a2.is_proved());
    let view_alpha_a2 =
        CandidateReleaseView::from_proved_module(rep_alpha_a2.proved.as_ref().unwrap(), 64);
    let rec_alpha_a2 = reconcile_release_set(&base_a2, &view_alpha_a2, true);
    assert!(
        rec_alpha_a2.authorized,
        "benign alpha-rename of param `result -> a` must authorize: {:?}",
        rec_alpha_a2.violations
    );

    // Counterexample B (f21cc367f regression): Quantifier variable named `result` shadows return value!
    let orig_b = r#"pub fn f() -> i32 {
    return 7;
}

pub #spec f {
    ensures exists p: u8, result == 7
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let (_, _, base_b) = prove_and_persist_baseline(&dir, "b_orig.zil", orig_b, "10d-p0-2-b");
    let base_b_pc = base_b.required_obligations[0]
        .public_contract
        .as_ref()
        .expect("b public_contract");
    assert_eq!(
        base_b_pc.ensures_clauses,
        vec!["(exists __zil_qb_0: u8 => (result == 7))".to_owned()]
    );

    let shadow_b = r#"pub fn f() -> i32 {
    return 42;
}

pub #spec f {
    ensures exists result: u8, result == 7
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let shadow_b_path = dir.join("b_shadow.zil");
    write_file(&shadow_b_path, shadow_b);
    let rep_shadow_b = prove_path(&shadow_b_path, &opts);
    let proved_b = rep_shadow_b
        .proved
        .as_ref()
        .expect("shadow b must produce ProvedModule");
    let view_b = CandidateReleaseView::from_proved_module(proved_b, 64);
    let shadow_pc = view_b
        .entries
        .iter()
        .find(|e| e.id == base_b.required_obligations[0].id)
        .and_then(|e| e.public_contract.as_ref())
        .expect("shadow b public_contract");
    assert_eq!(
        shadow_pc.ensures_clauses,
        vec!["(exists __zil_qb_0: u8 => (__zil_qb_0 == 7))".to_owned()],
        "quantifier binder `exists result: u8` MUST shadow return value `result`"
    );
    let rec_b = reconcile_release_set(&base_b, &view_b, true);
    assert!(
        !rec_b.authorized,
        "P0-2 Counterexample B (f21cc367f regression): `exists result: u8, result == 7` MUST NOT satisfy `exists p: u8, result == 7`!"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn boss_10d_p0_3_spec_local_let_metadata_and_alpha_rename_e2e() {
    let dir = temp_dir("boss-10d-p0-3-spec-let");
    let opts = strict_hybrid_cli_opts();

    // Part 1: Spec-local `let` referenced in `ensures result == t` — verify `obligation_meta`
    // inlines `let` capture-avoidingly, mutating `let t = x + 1` -> `let t = x + 2` changes
    // `proposition_fp`, `precondition_fp`, and `ensures_clauses`, while alpha-renaming `t -> u`
    // preserves all fingerprints identically.
    let orig_src = r#"pub fn f(x: i32) -> i32 {
    return x + 1;
}

pub #spec f {
    let t = x + 1
    requires 0 <= x && x < 100
    ensures result == t
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let mut_src = r#"pub fn f(x: i32) -> i32 {
    return x + 2;
}

pub #spec f {
    let t = x + 2
    requires 0 <= x && x < 100
    ensures result == t
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let alpha_src = r#"pub fn f(x: i32) -> i32 {
    return x + 1;
}

pub #spec f {
    let u = x + 1
    requires 0 <= x && x < 100
    ensures result == u
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let orig_path = dir.join("let_orig.zil");
    let mut_path = dir.join("let_mut.zil");
    let alpha_path = dir.join("let_alpha.zil");
    write_file(&orig_path, orig_src);
    write_file(&mut_path, mut_src);
    write_file(&alpha_path, alpha_src);

    let orig_proved = prove_path(&orig_path, &opts)
        .proved
        .expect("let_orig proved module");
    let mut_proved = prove_path(&mut_path, &opts)
        .proved
        .expect("let_mut proved module");
    let alpha_proved = prove_path(&alpha_path, &opts)
        .proved
        .expect("let_alpha proved module");

    let orig_meta = &orig_proved.obligation_meta["spec_clause::f::ensures_0"];
    let mut_meta = &mut_proved.obligation_meta["spec_clause::f::ensures_0"];
    let alpha_meta = &alpha_proved.obligation_meta["spec_clause::f::ensures_0"];

    assert_ne!(
        orig_meta.proposition_fp, mut_meta.proposition_fp,
        "modifying spec-local `let t = x + 1` -> `let t = x + 2` MUST change proposition_fp"
    );
    assert_ne!(
        orig_meta.precondition_fp, mut_meta.precondition_fp,
        "modifying spec-local `let t = x + 1` -> `let t = x + 2` MUST change precondition_fp"
    );
    assert_eq!(
        orig_meta.proposition_fp, alpha_meta.proposition_fp,
        "alpha-renaming spec-local `let t -> u` MUST preserve proposition_fp"
    );
    assert_eq!(
        orig_meta.precondition_fp, alpha_meta.precondition_fp,
        "alpha-renaming spec-local `let t -> u` MUST preserve precondition_fp"
    );
    assert_eq!(
        orig_meta.model_domain_fp, alpha_meta.model_domain_fp,
        "alpha-renaming spec-local `let t -> u` MUST preserve model_domain_fp"
    );

    let orig_view = CandidateReleaseView::from_proved_module(&orig_proved, 64);
    let mut_view = CandidateReleaseView::from_proved_module(&mut_proved, 64);
    let orig_pc = orig_view.entries[0]
        .public_contract
        .as_ref()
        .expect("orig public_contract");
    let mut_pc = mut_view.entries[0]
        .public_contract
        .as_ref()
        .expect("mut public_contract");
    assert_eq!(
        orig_pc.ensures_clauses,
        vec!["(result == (__zil_fp_0 + 1))".to_owned()]
    );
    assert_eq!(
        mut_pc.ensures_clauses,
        vec!["(result == (__zil_fp_0 + 2))".to_owned()]
    );
    assert!(matches!(
        check_public_compatibility(orig_pc, mut_pc),
        CompatVerdict::Incompatible { .. }
    ));

    // Part 2: E2E proved baseline with spec-local `let` calling a helper function —
    // declaration-order `D(let t)` requires `requires` to precede `let t = helper(x)`
    // (negative control: putting `let` before `requires` is rejected by `D(let)`!),
    // mutating the helper MUST change `contract_deps_fp` and block release (`NeedsReview`),
    // while alpha-renaming `let t -> let u` MUST authorize cleanly!
    let dep_unguarded_src = r#"pub fn helper(x: i32) -> i32 {
    return x + 1;
}

pub fn f(x: i32) -> i32 {
    return x + 1;
}

pub #spec f {
    let t = helper(x)
    requires 0 <= x && x < 100
    no_trap
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let dep_unguarded_path = dir.join("let_dep_unguarded.zil");
    write_file(&dep_unguarded_path, dep_unguarded_src);
    let rep_unguarded = prove_path(&dep_unguarded_path, &opts);
    assert!(
        !rep_unguarded.is_proved(),
        "unguarded `let t = helper(x)` before `requires` MUST be rejected by declaration-order D(let)"
    );

    let dep_orig_src = r#"pub fn helper(x: i32) -> i32 {
    return x + 1;
}

pub fn f(x: i32) -> i32 {
    return x + 1;
}

pub #spec f {
    requires 0 <= x && x < 100
    let t = helper(x)
    no_trap
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let (_, _, dep_baseline) =
        prove_and_persist_baseline(&dir, "let_dep_orig.zil", dep_orig_src, "10d-p0-3-let-dep");

    let dep_mut_src = dep_orig_src.replace(
        "return x + 1;\n}\n\npub fn f",
        "return x + 2;\n}\n\npub fn f",
    );
    let dep_mut_path = dir.join("let_dep_mut.zil");
    write_file(&dep_mut_path, &dep_mut_src);
    let rep_dep_mut = prove_path(&dep_mut_path, &opts);
    assert!(rep_dep_mut.is_proved());
    let view_dep_mut =
        CandidateReleaseView::from_proved_module(rep_dep_mut.proved.as_ref().unwrap(), 64);
    let rec_dep_mut = reconcile_release_set(&dep_baseline, &view_dep_mut, true);
    assert!(
        !rec_dep_mut.authorized,
        "mutating helper referenced by spec-local `let` MUST block release!"
    );
    assert!(
        rec_dep_mut
            .violations
            .iter()
            .any(|v| matches!(v, ReleaseViolationKind::NeedsReview { .. })),
        "expected NeedsReview when spec-local `let` helper dependency changes, got: {:?}",
        rec_dep_mut.violations
    );

    let dep_alpha_src = dep_orig_src.replace("let t = helper(x)", "let u = helper(x)");
    let dep_alpha_path = dir.join("let_dep_alpha.zil");
    write_file(&dep_alpha_path, &dep_alpha_src);
    let rep_dep_alpha = prove_path(&dep_alpha_path, &opts);
    assert!(rep_dep_alpha.is_proved());
    let view_dep_alpha =
        CandidateReleaseView::from_proved_module(rep_dep_alpha.proved.as_ref().unwrap(), 64);
    let rec_dep_alpha = reconcile_release_set(&dep_baseline, &view_dep_alpha, true);
    assert!(
        rec_dep_alpha.authorized,
        "alpha-renaming spec-local `let t -> u` MUST authorize cleanly: {:?}",
        rec_dep_alpha.violations
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn boss_10d_p0_a_method_dependency_s_valid_counterexample_e2e() {
    let dir = temp_dir("boss-10d-p0-a-s-valid");
    let opts = strict_hybrid_cli_opts();

    // Boss's exact `S::valid` method-dependency counterexample:
    // Original: `valid()` always returns `true`, `f` returns `7`.
    let orig_src = r#"pub struct S {
    pub v: i32,
}

impl S {
    pub fn valid(self^) -> bool {
        return true;
    }
}

pub fn f(x: S^) -> i32 {
    return 7;
}

pub #spec f {
    requires x.valid()
    no_trap
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let (_, _, baseline) =
        prove_and_persist_baseline(&dir, "s_valid_orig.zil", orig_src, "10d-p0-a-s-valid");

    // Mutated: `valid()` narrowed to `self.v < 2147483647` AND `f` changed to `x.v + 1`.
    // Candidate proves locally, but fixed release baseline MUST block (`NeedsReview`)!
    let mut_src = r#"pub struct S {
    pub v: i32,
}

impl S {
    pub fn valid(self^) -> bool {
        return self.v < 2147483647;
    }
}

pub fn f(x: S^) -> i32 {
    return x.v + 1;
}

pub #spec f {
    requires x.valid()
    no_trap
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let mut_path = dir.join("s_valid_mut.zil");
    write_file(&mut_path, mut_src);
    let rep_mut = prove_path(&mut_path, &opts);
    assert!(
        rep_mut.is_proved(),
        "S::valid mutated candidate should prove locally: {:?}",
        rep_mut.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
    let view_mut = CandidateReleaseView::from_proved_module(rep_mut.proved.as_ref().unwrap(), 64);
    let rec_mut = reconcile_release_set(&baseline, &view_mut, true);
    assert!(
        !rec_mut.authorized,
        "Boss P0-A S::valid counterexample MUST block release authorization!"
    );
    assert_eq!(rec_mut.local_verdict, ProveVerdict::Proved);
    assert!(
        rec_mut
            .violations
            .iter()
            .any(|v| matches!(v, ReleaseViolationKind::NeedsReview { .. })),
        "expected NeedsReview for S::valid method dependency change, got: {:?}",
        rec_mut.violations
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn boss_10d_p0_4_law_visibility_model_alpha_rename_and_spec_reorder_e2e() {
    let dir = temp_dir("boss-10d-p0-4");
    let opts = strict_hybrid_cli_opts();

    // 1. `pub #law` -> `#law` MUST block with VisibilityReduced / TargetVisibilityReduced!
    let law_pub_src = r#"pub #law id_law(x: i32): x == x

pub fn main() -> i32 {
    return 0;
}
"#;
    let (_, _, law_baseline) =
        prove_and_persist_baseline(&dir, "law_pub.zil", law_pub_src, "10d-p0-4-law");
    let law_priv_src = r#"#law id_law(x: i32): x == x

pub fn main() -> i32 {
    return 0;
}
"#;
    let law_priv_path = dir.join("law_priv.zil");
    write_file(&law_priv_path, law_priv_src);
    let rep_law_priv = prove_path(&law_priv_path, &opts);
    assert!(
        rep_law_priv.is_proved(),
        "private #law must still prove locally: {:?}",
        rep_law_priv
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.failures)
    );
    let view_law_priv =
        CandidateReleaseView::from_proved_module(rep_law_priv.proved.as_ref().unwrap(), 64);
    let rec_law = reconcile_release_set(&law_baseline, &view_law_priv, true);
    assert!(
        !rec_law.authorized,
        "narrowing `pub #law` -> `#law` MUST block release!"
    );
    assert!(
        rec_law.violations.iter().any(|v| matches!(
            v,
            ReleaseViolationKind::VisibilityReduced { .. }
                | ReleaseViolationKind::TargetVisibilityReduced { .. }
        )),
        "expected VisibilityReduced/TargetVisibilityReduced for pub #law -> #law, got: {:?}",
        rec_law.violations
    );

    // 2. Model parameter safe alpha-rename `refval(x: i32) -> i32 { x }` -> `refval(z: i32) -> i32 { z }`
    //    MUST preserve all fingerprints and authorize cleanly (`authorized == true`)!
    let model_x_src = r#"pub #model fn refval(x: i32) -> i32 {
    x
}

pub fn f(a: i32) -> i32 {
    return a;
}

pub #spec f {
    ensures result == refval(a)
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let (_, _, model_baseline) =
        prove_and_persist_baseline(&dir, "model_x.zil", model_x_src, "10d-p0-4-model-alpha");
    let model_z_src = r#"pub #model fn refval(z: i32) -> i32 {
    z
}

pub fn f(a: i32) -> i32 {
    return a;
}

pub #spec f {
    ensures result == refval(a)
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let model_z_path = dir.join("model_z.zil");
    write_file(&model_z_path, model_z_src);
    let rep_model_z = prove_path(&model_z_path, &opts);
    assert!(
        rep_model_z.is_proved(),
        "alpha-renamed model candidate must prove: {:?}",
        rep_model_z
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.failures)
    );
    let view_model_z =
        CandidateReleaseView::from_proved_module(rep_model_z.proved.as_ref().unwrap(), 64);
    let rec_model_z = reconcile_release_set(&model_baseline, &view_model_z, true);
    assert!(
        rec_model_z.authorized,
        "alpha-renaming #model param x -> z MUST authorize cleanly: {:?}",
        rec_model_z.violations
    );

    // 3. Spec block reorder `[pub #spec f, #spec f]` <-> `[#spec f, pub #spec f]` MUST authorize!
    let reorder_orig_src = r#"pub fn f(x: i32) -> i32 {
    return x;
}

pub #spec f {
    ensures result == x
}

#spec f {
    ensures result >= x
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let (_, _, reorder_baseline) = prove_and_persist_baseline(
        &dir,
        "reorder_orig.zil",
        reorder_orig_src,
        "10d-p0-4-reorder",
    );
    let reorder_swapped_src = r#"pub fn f(x: i32) -> i32 {
    return x;
}

#spec f {
    ensures result >= x
}

pub #spec f {
    ensures result == x
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let reorder_swapped_path = dir.join("reorder_swapped.zil");
    write_file(&reorder_swapped_path, reorder_swapped_src);
    let rep_swapped = prove_path(&reorder_swapped_path, &opts);
    assert!(rep_swapped.is_proved());
    let view_swapped =
        CandidateReleaseView::from_proved_module(rep_swapped.proved.as_ref().unwrap(), 64);
    let rec_swapped = reconcile_release_set(&reorder_baseline, &view_swapped, true);
    assert!(
        rec_swapped.authorized,
        "reordering [pub #spec f, #spec f] <-> [#spec f, pub #spec f] MUST authorize: {:?}",
        rec_swapped.violations
    );

    // 3b. Narrowing `pub #spec f` -> `#spec f` in multi-block spec MUST STILL BLOCK!
    let reorder_hidden_src = r#"pub fn f(x: i32) -> i32 {
    return x;
}

#spec f {
    ensures result == x
}

#spec f {
    ensures result >= x
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let reorder_hidden_path = dir.join("reorder_hidden.zil");
    write_file(&reorder_hidden_path, reorder_hidden_src);
    let rep_hidden = prove_path(&reorder_hidden_path, &opts);
    assert!(rep_hidden.is_proved());
    let view_hidden =
        CandidateReleaseView::from_proved_module(rep_hidden.proved.as_ref().unwrap(), 64);
    let rec_hidden = reconcile_release_set(&reorder_baseline, &view_hidden, true);
    assert!(
        !rec_hidden.authorized,
        "narrowing pub #spec f to private in multi-block spec MUST block!"
    );
    assert!(
        rec_hidden
            .violations
            .iter()
            .any(|v| matches!(v, ReleaseViolationKind::VisibilityReduced { .. })),
        "expected VisibilityReduced, got: {:?}",
        rec_hidden.violations
    );

    // 4. Deleting one of two `pub #spec f` blocks MUST STILL BLOCK (1-to-1 injectivity)!
    let two_pub_src = r#"pub fn f(x: i32) -> i32 {
    return x;
}

pub #spec f {
    ensures result == x
}

pub #spec f {
    ensures result >= x
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let (_, _, two_pub_baseline) =
        prove_and_persist_baseline(&dir, "two_pub.zil", two_pub_src, "10d-p0-4-two-pub");
    let one_pub_src = r#"pub fn f(x: i32) -> i32 {
    return x;
}

pub #spec f {
    ensures result == x
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let one_pub_path = dir.join("one_pub.zil");
    write_file(&one_pub_path, one_pub_src);
    let rep_one_pub = prove_path(&one_pub_path, &opts);
    assert!(rep_one_pub.is_proved());
    let view_one_pub =
        CandidateReleaseView::from_proved_module(rep_one_pub.proved.as_ref().unwrap(), 64);
    let rec_one_pub = reconcile_release_set(&two_pub_baseline, &view_one_pub, true);
    assert!(
        !rec_one_pub.authorized,
        "deleting one of two pub #spec f blocks MUST be blocked (1-to-1 injectivity)"
    );
    assert!(
        rec_one_pub
            .violations
            .iter()
            .any(|v| matches!(v, ReleaseViolationKind::MissingRequired { .. })),
        "expected MissingRequired when one of two pub #spec blocks is deleted, got: {:?}",
        rec_one_pub.violations
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn boss_10d_p0_4_public_model_e2e_referenced_unreferenced_hybrid_and_lean() {
    let dir = temp_dir("boss-10d-p0-4-public-model-e2e");
    let opts_hybrid = strict_hybrid_cli_opts();

    // 1. Boss exact counterexample (referenced `pub #model fn refval` -> private `#model fn refval`):
    let orig_ref = r#"pub #model fn refval(x: i32) -> i32 { x }

pub fn f(a: i32) -> i32 {
    return a;
}

pub #spec f {
    ensures result == refval(a)
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let (orig_path, _, base_ref) =
        prove_and_persist_baseline(&dir, "pub_model_ref.zil", orig_ref, "10d-p0-4-ref");
    let orig_rep = prove_path(&orig_path, &opts_hybrid);
    let orig_proved = orig_rep.proved.as_ref().expect("orig_ref proved module");
    assert!(
        base_ref
            .required_obligations
            .iter()
            .any(|o| o.id == "model::refval"
                && o.block_visibility == BlockVisibility::Public
                && o.target_visibility == BlockVisibility::Public),
        "fixed baseline MUST record independent public commitment `model::refval`: {:?}",
        base_ref
            .required_obligations
            .iter()
            .map(|o| (&o.id, o.block_visibility, o.target_visibility))
            .collect::<Vec<_>>()
    );
    assert!(
        orig_proved
            .trust_ledger
            .obligations
            .iter()
            .any(|o| o.name == "model::refval" && o.status == ObligationStatus::ProvedKernel),
        "kernel MUST emit ProvedKernel obligation for `model::refval`"
    );

    // 1a. Hiding `pub #model` -> `#model` MUST block fixed-baseline release authorization!
    let hidden_ref = orig_ref.replacen("pub #model fn refval", "#model fn refval", 1);
    let hidden_ref_path = dir.join("pub_model_ref_hidden.zil");
    write_file(&hidden_ref_path, &hidden_ref);
    let rep_hidden = prove_path(&hidden_ref_path, &opts_hybrid);
    assert!(rep_hidden.is_proved(), "hidden model still proves locally");
    let view_hidden =
        CandidateReleaseView::from_proved_module(rep_hidden.proved.as_ref().unwrap(), 64);
    let rec_hidden = reconcile_release_set(&base_ref, &view_hidden, true);
    assert!(
        !rec_hidden.authorized,
        "turning referenced `pub #model refval` private MUST block release authorization!"
    );
    assert!(
        rec_hidden.violations.iter().any(|v| matches!(
            v,
            ReleaseViolationKind::VisibilityReduced { id, .. }
                | ReleaseViolationKind::TargetVisibilityReduced { id, .. }
                if id == "model::refval"
        )),
        "expected VisibilityReduced/TargetVisibilityReduced on `model::refval`, got: {:?}",
        rec_hidden.violations
    );

    // 1b. Safe alpha-rename of model param `x -> z` MUST still authorize cleanly!
    let renamed_ref = orig_ref.replace(
        "pub #model fn refval(x: i32) -> i32 { x }",
        "pub #model fn refval(z: i32) -> i32 { z }",
    );
    let renamed_ref_path = dir.join("pub_model_ref_rename.zil");
    write_file(&renamed_ref_path, &renamed_ref);
    let rep_renamed = prove_path(&renamed_ref_path, &opts_hybrid);
    assert!(rep_renamed.is_proved());
    let view_renamed =
        CandidateReleaseView::from_proved_module(rep_renamed.proved.as_ref().unwrap(), 64);
    let rec_renamed = reconcile_release_set(&base_ref, &view_renamed, true);
    assert!(
        rec_renamed.authorized,
        "alpha-renaming `pub #model fn refval(x)` -> `(z)` MUST authorize cleanly: {:?}",
        rec_renamed.violations
    );

    // 1c. Changing `pub #model` return type or body MUST block release!
    let body_changed_ref = orig_ref.replace(
        "pub #model fn refval(x: i32) -> i32 { x }",
        "pub #model fn refval(x: i32) -> i32 { x + 0 }",
    );
    let body_changed_path = dir.join("pub_model_ref_body.zil");
    write_file(&body_changed_path, &body_changed_ref);
    let rep_body_changed = prove_path(&body_changed_path, &opts_hybrid);
    assert!(rep_body_changed.is_proved());
    let view_body_changed =
        CandidateReleaseView::from_proved_module(rep_body_changed.proved.as_ref().unwrap(), 64);
    let rec_body_changed = reconcile_release_set(&base_ref, &view_body_changed, true);
    assert!(
        !rec_body_changed.authorized,
        "modifying `pub #model refval` body MUST block automatic release (NeedsReview/Incompatible)"
    );

    // 2. UNREFERENCED `pub #model` turned private or deleted MUST STILL BLOCK release!
    let orig_unref = r#"pub #model fn exported_math(x: i32) -> i64 { x + 1 }

pub fn f(a: i32) -> i32 {
    return a;
}

pub #spec f {
    ensures result == a
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let (_, _, base_unref) =
        prove_and_persist_baseline(&dir, "pub_model_unref.zil", orig_unref, "10d-p0-4-unref");
    assert!(
        base_unref
            .required_obligations
            .iter()
            .any(|o| o.id == "model::exported_math"),
        "fixed baseline MUST record unreferenced public model `model::exported_math`"
    );

    let hidden_unref =
        orig_unref.replacen("pub #model fn exported_math", "#model fn exported_math", 1);
    let hidden_unref_path = dir.join("pub_model_unref_hidden.zil");
    write_file(&hidden_unref_path, &hidden_unref);
    let rep_hidden_unref = prove_path(&hidden_unref_path, &opts_hybrid);
    assert!(rep_hidden_unref.is_proved());
    let view_hidden_unref =
        CandidateReleaseView::from_proved_module(rep_hidden_unref.proved.as_ref().unwrap(), 64);
    let rec_hidden_unref = reconcile_release_set(&base_unref, &view_hidden_unref, true);
    assert!(
        !rec_hidden_unref.authorized,
        "hiding UNREFERENCED `pub #model exported_math` MUST block release authorization!"
    );

    let deleted_unref = orig_unref.replace(
        "pub #model fn exported_math(x: i32) -> i64 { x + 1 }\n\n",
        "",
    );
    let deleted_unref_path = dir.join("pub_model_unref_deleted.zil");
    write_file(&deleted_unref_path, &deleted_unref);
    let rep_deleted_unref = prove_path(&deleted_unref_path, &opts_hybrid);
    assert!(rep_deleted_unref.is_proved());
    let view_deleted_unref =
        CandidateReleaseView::from_proved_module(rep_deleted_unref.proved.as_ref().unwrap(), 64);
    let rec_deleted_unref = reconcile_release_set(&base_unref, &view_deleted_unref, true);
    assert!(
        !rec_deleted_unref.authorized,
        "deleting UNREFERENCED `pub #model exported_math` MUST block release authorization!"
    );
    assert!(
        rec_deleted_unref
            .violations
            .iter()
            .any(|v| matches!(v, ReleaseViolationKind::MissingRequired { id, .. } if id == "model::exported_math")),
        "expected MissingRequired on `model::exported_math`, got: {:?}",
        rec_deleted_unref.violations
    );

    // 3. StrictLean parity (when real `lean` is available): `pub #model` promotes to
    //    `ProvedLeanExternal` and hiding it still blocks fixed-baseline release!
    if zil_prove::resolve_lean_binary().is_some() {
        let mut opts_lean = strict_hybrid_cli_opts();
        opts_lean.prove.policy = Some(ProofPolicy::StrictLean);
        let lean_orig_path = dir.join("pub_model_lean_orig.zil");
        write_file(&lean_orig_path, orig_ref);
        let rep_lean_orig = prove_path(&lean_orig_path, &opts_lean);
        assert!(
            rep_lean_orig.is_proved(),
            "StrictLean must prove `pub #model fn refval` + `f`: verdict={:?} failures={:?} obs={:?}",
            rep_lean_orig.policy_verdict(),
            rep_lean_orig
                .proved
                .as_ref()
                .map(|p| &p.trust_ledger.failures),
            rep_lean_orig
                .proved
                .as_ref()
                .map(|p| &p.trust_ledger.obligations)
        );
        let lean_proved = rep_lean_orig.proved.as_ref().unwrap();
        assert!(
            lean_proved
                .trust_ledger
                .obligations
                .iter()
                .any(|o| o.name == "model::refval"
                    && o.status == ObligationStatus::ProvedLeanExternal),
            "StrictLean MUST promote `model::refval` to ProvedLeanExternal"
        );
        let lean_base = ReleaseBaseline::from_proved_module(
            lean_proved,
            "10d-p0-4-lean",
            64,
            ProofPolicy::StrictLean,
        );
        let rep_lean_hidden = prove_path(&hidden_ref_path, &opts_lean);
        assert!(rep_lean_hidden.is_proved());
        let view_lean_hidden =
            CandidateReleaseView::from_proved_module(rep_lean_hidden.proved.as_ref().unwrap(), 64);
        let rec_lean_hidden = reconcile_release_set(&lean_base, &view_lean_hidden, true);
        assert!(
            !rec_lean_hidden.authorized,
            "StrictLean fixed baseline MUST also block hiding `pub #model refval`"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn boss_r5_p0_special_callee_names_dependency_tracking_matrix_and_prefix_v4_baseline() {
    let dir = temp_dir("boss-r5-p0-special-callee-deps");
    let opts = strict_hybrid_cli_opts();

    // First compute the exact empty-contract-deps fingerprint (which pre-fix `6a28c881d` emitted
    // whenever a callee named `result` / `__zil_fp_*` / `__zil_qb_*` was erroneously filtered out).
    let empty_deps_src = r#"pub fn empty_ref(x: i32) -> i32 {
    return x;
}

pub #spec empty_ref {
    ensures result == x
}

pub fn main() -> i32 {
    return 0;
}
"#;
    let empty_deps_path = dir.join("empty_deps_ref.zil");
    write_file(&empty_deps_path, empty_deps_src);
    let empty_proved = prove_path(&empty_deps_path, &opts)
        .proved
        .expect("empty_deps_ref proved");
    let empty_deps_fp = empty_proved.obligation_meta["spec_clause::empty_ref::ensures_0"]
        .model_domain_fp
        .clone();
    assert!(!empty_deps_fp.is_empty());

    // Helper: construct a pre-fix v4 baseline (same schema/binding_encoding_version=4, but with
    // `model_domain_fp` reverted to the pre-fix empty-deps fingerprint as emitted by `6a28c881d`).
    let make_prefix_v4_baseline = |base: &ReleaseBaseline| -> ReleaseBaseline {
        let mut legacy = base.clone();
        for req in &mut legacy.required_obligations {
            if let Some(pc) = &mut req.public_contract {
                pc.model_domain_fp = empty_deps_fp.clone();
            }
        }
        let legacy = legacy.with_integrity_hash();
        let json = legacy.to_json();
        ReleaseBaseline::from_json(&json).expect("re-sealed pre-fix v4 baseline must parse cleanly")
    };

    let assert_needs_review_both = |label: &str,
                                    fixed_base: &ReleaseBaseline,
                                    prefix_base: &ReleaseBaseline,
                                    cand_path: &PathBuf| {
        let rep = prove_path(cand_path, &opts);
        assert!(
            rep.is_proved(),
            "{label}: candidate must still prove locally: verdict={:?} failures={:?}",
            rep.policy_verdict(),
            rep.proved.as_ref().map(|p| &p.trust_ledger.failures)
        );
        let proved = rep.proved.as_ref().unwrap();
        let view = CandidateReleaseView::from_proved_module(proved, 64);

        let rec = reconcile_release_set(fixed_base, &view, true);
        assert!(
            !rec.authorized,
            "{label}: MUST block release authorization on fixed v4 baseline!"
        );
        assert!(
            rec.violations
                .iter()
                .any(|v| matches!(v, ReleaseViolationKind::NeedsReview { .. })),
            "{label}: expected NeedsReview violation, got: {:?}",
            rec.violations
        );

        let rec_prefix = reconcile_release_set(prefix_base, &view, true);
        assert!(
            !rec_prefix.authorized,
            "{label}: MUST ALSO block release authorization against pre-fix 6a28c881d v4 baseline!"
        );
        assert!(
            rec_prefix
                .violations
                .iter()
                .any(|v| matches!(v, ReleaseViolationKind::NeedsReview { .. })),
            "{label}: expected NeedsReview against pre-fix v4 baseline, got: {:?}",
            rec_prefix.violations
        );
    };

    // Cover all 3 Boss special names (`result`, `__zil_fp_0`, `__zil_qb_0`) plus an additional
    // `__zil_fp_` prefix identifier across all 6 mutation classes (= 24 negative cases, strictly
    // superseding all 18 Boss counterexamples) plus positive controls for each special name.
    for callee in ["result", "__zil_fp_0", "__zil_qb_0", "__zil_fp_custom"] {
        let tag = callee.replace("__", "u");

        // 1. Precondition dependency tightened + target implementation changed (Boss Counterexample A)
        //    + 3. Precondition dependency tightened ONLY (target unchanged)
        //    + Positive controls (unchanged, alpha-rename, unrelated fn edit).
        let pre_orig = format!(
            r#"fn {callee}(x: i32) -> bool {{
    return true;
}}

fn unrelated(z: i32) -> i32 {{
    return z;
}}

pub fn next(x: i32) -> i32 {{
    return x;
}}

pub #spec next {{
    requires {callee}(x)
    no_trap
}}

pub fn main() -> i32 {{
    return 0;
}}
"#
        );
        let (pre_orig_path, _, pre_base) = prove_and_persist_baseline(
            &dir,
            &format!("pre_orig_{tag}.zil"),
            &pre_orig,
            &format!("r5-pre-{tag}"),
        );
        let pre_prefix_base = make_prefix_v4_baseline(&pre_base);

        // Verify `contract_deps_fp` actually tracks the special-named callee (≠ empty_deps_fp).
        let pre_orig_proved = prove_path(&pre_orig_path, &opts)
            .proved
            .expect("pre_orig proved");
        assert_ne!(
            pre_orig_proved.obligation_meta["spec_clause::next::no_trap"].model_domain_fp,
            empty_deps_fp,
            "callee `{callee}` MUST NOT be filtered out of contract_deps_fp!"
        );

        // (1) Tighten precondition dep + change target impl `x -> x + 1` -> NeedsReview!
        let pre_both_mut = format!(
            r#"fn {callee}(x: i32) -> bool {{
    return x < 2147483647;
}}

fn unrelated(z: i32) -> i32 {{
    return z;
}}

pub fn next(x: i32) -> i32 {{
    return x + 1;
}}

pub #spec next {{
    requires {callee}(x)
    no_trap
}}

pub fn main() -> i32 {{
    return 0;
}}
"#
        );
        let pre_both_path = dir.join(format!("pre_both_mut_{tag}.zil"));
        write_file(&pre_both_path, &pre_both_mut);
        assert_needs_review_both(
            &format!("pre_and_impl[{callee}]"),
            &pre_base,
            &pre_prefix_base,
            &pre_both_path,
        );

        // (3) Tighten precondition dep ONLY -> NeedsReview!
        let pre_only_mut = pre_orig.replace("return true;", "return x < 100;");
        let pre_only_path = dir.join(format!("pre_only_mut_{tag}.zil"));
        write_file(&pre_only_path, &pre_only_mut);
        assert_needs_review_both(
            &format!("pre_only[{callee}]"),
            &pre_base,
            &pre_prefix_base,
            &pre_only_path,
        );

        // Positive controls: unchanged, param alpha-rename, and unrelated fn edit MUST authorize!
        for (ctrl_label, ctrl_src) in [
            ("unchanged", pre_orig.clone()),
            (
                "alpha_rename",
                format!(
                    r#"fn {callee}(y: i32) -> bool {{
    return true;
}}

fn unrelated(z: i32) -> i32 {{
    return z;
}}

pub fn next(v: i32) -> i32 {{
    return v;
}}

pub #spec next {{
    requires {callee}(v)
    no_trap
}}

pub fn main() -> i32 {{
    return 0;
}}
"#
                ),
            ),
            (
                "unrelated_edit",
                pre_orig.replace("return z;", "return z + 0;"),
            ),
        ] {
            let cp = dir.join(format!("pre_ctrl_{ctrl_label}_{tag}.zil"));
            write_file(&cp, &ctrl_src);
            let rep = prove_path(&cp, &opts);
            assert!(rep.is_proved(), "{ctrl_label}[{callee}] must prove locally");
            let view = CandidateReleaseView::from_proved_module(rep.proved.as_ref().unwrap(), 64);
            let rec = reconcile_release_set(&pre_base, &view, true);
            assert!(
                rec.authorized,
                "positive control {ctrl_label}[{callee}] MUST authorize cleanly: {:?}",
                rec.violations
            );
        }

        // (2) Postcondition dependency + target implementation changed (Boss Counterexample B)
        let post_orig = format!(
            r#"pub fn {callee}(x: i32) -> i32 {{
    return x;
}}

pub fn read(x: i32) -> i32 {{
    return x;
}}

pub #spec read {{
    ensures result == {callee}(x)
}}

pub fn main() -> i32 {{
    return 0;
}}
"#
        );
        let (_, _, post_base) = prove_and_persist_baseline(
            &dir,
            &format!("post_orig_{tag}.zil"),
            &post_orig,
            &format!("r5-post-{tag}"),
        );
        let post_prefix_base = make_prefix_v4_baseline(&post_base);

        let post_mut = format!(
            r#"pub fn {callee}(x: i32) -> i32 {{
    return 42;
}}

pub fn read(x: i32) -> i32 {{
    return 42;
}}

pub #spec read {{
    ensures result == {callee}(x)
}}

pub fn main() -> i32 {{
    return 0;
}}
"#
        );
        let post_mut_path = dir.join(format!("post_mut_{tag}.zil"));
        write_file(&post_mut_path, &post_mut);
        assert_needs_review_both(
            &format!("post_and_impl[{callee}]"),
            &post_base,
            &post_prefix_base,
            &post_mut_path,
        );

        // (4) Private `#model` with special name modified
        let model_orig = format!(
            r#"#model fn {callee}(x: i32) -> i32 {{ x }}

pub fn read_m(x: i32) -> i32 {{
    return x;
}}

pub #spec read_m {{
    ensures result == {callee}(x)
}}

pub fn main() -> i32 {{
    return 0;
}}
"#
        );
        let (_, _, model_base) = prove_and_persist_baseline(
            &dir,
            &format!("model_orig_{tag}.zil"),
            &model_orig,
            &format!("r5-model-{tag}"),
        );
        let model_prefix_base = make_prefix_v4_baseline(&model_base);

        let model_mut = format!(
            r#"#model fn {callee}(x: i32) -> i32 {{ 42 }}

pub fn read_m(x: i32) -> i32 {{
    return 42;
}}

pub #spec read_m {{
    ensures result == {callee}(x)
}}

pub fn main() -> i32 {{
    return 0;
}}
"#
        );
        let model_mut_path = dir.join(format!("model_mut_{tag}.zil"));
        write_file(&model_mut_path, &model_mut);
        assert_needs_review_both(
            &format!("private_model[{callee}]"),
            &model_base,
            &model_prefix_base,
            &model_mut_path,
        );

        // (5) `.zilp` sidecar spec dependency with special name modified
        let sidecar_dir = dir.join(format!("sidecar_{tag}"));
        let _ = fs::create_dir_all(&sidecar_dir);
        let sidecar_zil_orig = format!(
            r#"fn {callee}(x: i32) -> bool {{
    return true;
}}

pub fn next_sc(x: i32) -> i32 {{
    return x;
}}

pub fn main() -> i32 {{
    return 0;
}}
"#
        );
        let sidecar_zilp = format!(
            r#"pub #spec next_sc {{
    requires {callee}(x)
    no_trap
}}
"#
        );
        let sidecar_zil_path = sidecar_dir.join("main.zil");
        let sidecar_zilp_path = sidecar_dir.join("main.zilp");
        write_file(&sidecar_zil_path, &sidecar_zil_orig);
        write_file(&sidecar_zilp_path, &sidecar_zilp);
        let rep_sc_orig = prove_path(&sidecar_zil_path, &opts);
        assert!(rep_sc_orig.is_proved());
        let sc_base = ReleaseBaseline::from_proved_module(
            rep_sc_orig.proved.as_ref().unwrap(),
            format!("r5-sidecar-{tag}"),
            64,
            ProofPolicy::StrictHybrid,
        );
        let sc_prefix_base = make_prefix_v4_baseline(&sc_base);

        let sidecar_zil_mut = format!(
            r#"fn {callee}(x: i32) -> bool {{
    return x < 2147483647;
}}

pub fn next_sc(x: i32) -> i32 {{
    return x + 1;
}}

pub fn main() -> i32 {{
    return 0;
}}
"#
        );
        write_file(&sidecar_zil_path, &sidecar_zil_mut);
        assert_needs_review_both(
            &format!("zilp_sidecar[{callee}]"),
            &sc_base,
            &sc_prefix_base,
            &sidecar_zil_path,
        );

        // (6) Spec-local `let` calling special-named helper modified
        let let_orig = format!(
            r#"fn {callee}(x: i32) -> i32 {{
    return x;
}}

pub fn read_let(x: i32) -> i32 {{
    return x;
}}

pub #spec read_let {{
    let t = {callee}(x)
    ensures result == t
}}

pub fn main() -> i32 {{
    return 0;
}}
"#
        );
        let (_, _, let_base) = prove_and_persist_baseline(
            &dir,
            &format!("let_orig_{tag}.zil"),
            &let_orig,
            &format!("r5-let-{tag}"),
        );
        let let_prefix_base = make_prefix_v4_baseline(&let_base);

        let let_mut = format!(
            r#"fn {callee}(x: i32) -> i32 {{
    return 42;
}}

pub fn read_let(x: i32) -> i32 {{
    return 42;
}}

pub #spec read_let {{
    let t = {callee}(x)
    ensures result == t
}}

pub fn main() -> i32 {{
    return 0;
}}
"#
        );
        let let_mut_path = dir.join(format!("let_mut_{tag}.zil"));
        write_file(&let_mut_path, &let_mut);
        assert_needs_review_both(
            &format!("spec_let[{callee}]"),
            &let_base,
            &let_prefix_base,
            &let_mut_path,
        );
    }

    let _ = fs::remove_dir_all(&dir);
}
