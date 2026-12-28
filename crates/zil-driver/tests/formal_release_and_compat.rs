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
use std::sync::atomic::{AtomicU64, Ordering};
use zil_base::ResultCategory;
use zil_driver::{
    BlockVisibility, CancellationToken, CandidateEvidence, CandidateReleaseView,
    CompatJustification, CompatVerdict, ObligationStatus, OverlayEntry, OverlayInputView,
    ProofPolicy, ProveCliOptions, ProveVerdict, PublicContractSummary,
    RELEASE_BASELINE_SCHEMA_VERSION, ReleaseBaseline, ReleaseViolationKind, RequiredObligation,
    SmtSolver, VerificationLevel, check_public_compatibility, prove_input_view,
    prove_input_view_report, prove_path, reconcile_release_set,
    reconcile_release_set_with_reviewed_baseline, verify_baseline_unchanged,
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
        proposition_fp: format!("prop_fp::{id}"),
        precondition_fp: format!("pre_fp::{id}"),
        target_pointer_width: pw,
        min_policy,
        allowed_assumptions: BTreeSet::new(),
        require_non_vacuous: true,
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
        proposition_fp: format!("prop_fp::{id}"),
        precondition_fp: format!("pre_fp::{id}"),
        target_pointer_width: pw,
        achieved_policy,
        used_assumptions: BTreeSet::new(),
        freshly_verified_or_replayed: true,
        dependency_closure_valid: true,
        vacuity_checked: true,
        status,
        compat_proof: None,
    }
}

fn base_contract(target: &str, requires: &[&str], ensures: &[&str]) -> PublicContractSummary {
    PublicContractSummary {
        target: target.to_owned(),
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
