#![cfg(feature = "formal")]
#![allow(clippy::field_reassign_with_default)]

//! End-to-End Benchmarks & Adversarial Mutation Suite for ZIL First-Class Formalization.
//!
//! Covers:
//! - B1: First-class `#model`/`#lemma`/`#law`/`Trait` contracts, K1–K8 Proof Kernel & Level-4 Lean 4 Comparator
//! - B2: Native `ArithCert` + dual `Vec.at_mut(i)` / `Vec.at_mut(j)` execution + `Proof<P>` authorization isolation
//! - B3: Real `examples/mainline/zui-vlist/` bug detection + patched L3 `--strict` (cvc5 + Alethe) + 18 source mutations
//! - B4: Sequential `trust` + `#ghost linear` + `Drop`/`close`/`defer` settlement + FFI `has_nul` preconditions
//! - B6: Bit-for-bit identical LLVM IR and native -O2 object bytes with vs. without formal annotations & `.zilp`
//! - B7: Independent generic async `PagedStream` protocol (producer + consumer + lemma + 8 source mutations)
//! - B8: Three structurally distinct protocols (`CountPages`, `RequestResponse`, `OpenUseClose` + 9 mutations)

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use zil_base::ResultCategory;
use zil_driver::{
    CompileOptions, FailureKind, NativeBackend, ObligationStatus, ProveCliOptions, ProveOptions,
    ProveVerdict, SmtSolver, Stage, VerificationLevel, compile_path, prove_path, prove_source,
};
use zil_prove::{
    ComparatorError, DomainReadFootprint, LeanProofReceipt, StateVersionTracker, TrustLedger,
    check_domain_stability, check_k3_strict_positivity, check_spec_fidelity, lower_spec_module,
    resolve_lean_binary, run_lean_verifier, run_lean_verifier_with_bin, verify_lean_receipt,
};

fn unique_temp_dir(prefix: &str) -> PathBuf {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("{prefix}_{}_{seq}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn exe_path(dir: &Path, stem: &str) -> PathBuf {
    let mut path = dir.join(stem);
    if !std::env::consts::EXE_EXTENSION.is_empty() {
        path.set_extension(std::env::consts::EXE_EXTENSION);
    }
    path
}

fn clang_bin() -> std::ffi::OsString {
    std::env::var_os("ZIL_CLANG").unwrap_or_else(|| "clang".into())
}

fn copy_dir_files(src: &Path, dst: &Path) {
    for entry in fs::read_dir(src).expect("read src dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_file() {
            let target = dst.join(entry.file_name());
            fs::copy(&path, &target).expect("copy file");
        }
    }
}

/// Complete single-record failure expectation binding `(owner, exact clause, phase, kind)`
/// (plus `sat` counterexample when `kind == FailureKind::Counterexample`) on the SAME
/// `FailureRecord`.
///
/// When a mutation can legally fail on multiple distinct causes, list explicit complete
/// `ExpectedFailureRule` alternatives rather than cross-combining arrays of phases, clauses,
/// or failure kinds.
#[derive(Clone, Copy, Debug)]
struct ExpectedFailureRule {
    owner: &'static str,
    clause: &'static str,
    phase: &'static str,
    kind: FailureKind,
}

fn validate_exact_clause_id(clause: &str) {
    assert!(
        clause.contains("::") && !clause.starts_with("::") && !clause.ends_with("::"),
        "expected clause `{clause}` MUST be an exact full clause ID (no bare names, no leading/trailing `::` wildcards)"
    );
}

fn owner_matches_exact_clause(owner: &str, clause: &str) -> bool {
    if owner.is_empty() {
        return false;
    }
    if let Some(rest) = clause.strip_prefix("spec_clause::") {
        let Some(target) = rest.split("::").next() else {
            return false;
        };
        if owner == target {
            return true;
        }
        if let Some((module_prefix, method_name)) = target.rsplit_once('.') {
            owner.starts_with(&format!("{module_prefix}."))
                && owner.ends_with(&format!("::{method_name}"))
        } else {
            !owner.contains('.') && owner.ends_with(&format!("::{target}"))
        }
    } else if let Some(proto) = clause.strip_prefix("protocol::") {
        owner == proto
    } else if let Some(rest) = clause.strip_prefix("no_trap::") {
        rest.split("::").next().is_some_and(|func| owner == func)
    } else if let Some(func) = clause.strip_prefix("drop_linear::") {
        owner == func
    } else if let Some(func) = clause.strip_prefix("ffi_nul::") {
        owner == func
    } else if let Some(func) = clause.strip_prefix("ffi_assumption::") {
        owner == func
    } else if let Some(rest) = clause.strip_prefix("ffi_pre::") {
        rest.split("::").next().is_some_and(|func| owner == func)
    } else if let Some(name) = clause.strip_prefix("lemma::") {
        owner == name
    } else if let Some(name) = clause.strip_prefix("proof_kernel::") {
        owner == name
    } else {
        false
    }
}

fn is_allowed_property_failure_kind(kind: FailureKind) -> bool {
    kind.is_genuine_property_rejection() || kind == FailureKind::CandidateCounterexample
}

fn failure_record_matches_rule(f: &zil_prove::FailureRecord, rule: &ExpectedFailureRule) -> bool {
    let owner_ok = f.owner.as_deref() == Some(rule.owner);
    let clause_ok = f.clause.as_deref() == Some(rule.clause);
    let phase_ok = f.phase == rule.phase;
    let kind_ok = f.kind == rule.kind && is_allowed_property_failure_kind(f.kind);
    let ce_ok = !matches!(
        f.kind,
        FailureKind::Counterexample | FailureKind::CandidateCounterexample
    ) || f
        .counterexample
        .as_deref()
        .is_some_and(|ce| ce.trim_start().starts_with("sat"));
    owner_ok && clause_ok && phase_ok && kind_ok && ce_ok
}

/// Fail-closed assertion requiring that the SAME single `FailureRecord` binds the exact
/// `(owner, clause, phase, kind)` and required `sat` counterexample for one of the explicit
/// complete `expected_rules`, NEVER accepting solver/tool errors, `Incomplete`, zero-obligation
/// runs, wildcard clause patterns, or cross-clause matches.
fn assert_exact_failure(
    label: &str,
    rep: &zil_driver::ProveReport,
    expected_rules: &[ExpectedFailureRule],
) {
    assert!(
        !expected_rules.is_empty(),
        "mutation `{label}` must specify at least one ExpectedFailureRule"
    );
    for rule in expected_rules {
        assert!(
            !rule.owner.is_empty(),
            "mutation `{label}` rule must specify a non-empty exact owner"
        );
        validate_exact_clause_id(rule.clause);
        assert!(
            is_allowed_property_failure_kind(rule.kind),
            "mutation `{label}` rule kind {:?} must be a property rejection or candidate counterexample",
            rule.kind
        );
    }
    let proved = rep.proved.as_ref().unwrap_or_else(|| {
        panic!(
            "mutation `{label}` must compile through Layer 1 so Layer 2 rejects the semantic property; diags={:?}",
            rep.diagnostics
        )
    });
    assert_eq!(
        rep.verdict(),
        Some(ProveVerdict::Failed),
        "mutation `{label}` must reach ProveVerdict::Failed (got {:?}); failures={:?}, obligations={:?}",
        rep.verdict(),
        proved.trust_ledger.failures,
        proved.trust_ledger.obligations
    );
    assert!(
        !proved.trust_ledger.obligations.is_empty(),
        "mutation `{label}` produced 0 obligations; cannot count as a genuine rejection"
    );
    assert!(
        !proved.trust_ledger.has_tool_or_infra_failure(),
        "mutation `{label}` encountered solver/tool failure (cannot pass as property refutation!): failures={:?}",
        proved.trust_ledger.failures
    );
    let matched = proved.trust_ledger.failures.iter().any(|f| {
        expected_rules
            .iter()
            .any(|rule| failure_record_matches_rule(f, rule))
    });
    assert!(
        matched,
        "mutation `{label}` did NOT fail on any expected exact (owner, clause, phase, kind, sat) rule on a single FailureRecord! expected rules={expected_rules:?}; actual failures={:?}; failed obligations={:?}",
        proved.trust_ledger.failures,
        proved
            .trust_ledger
            .obligations
            .iter()
            .filter(|o| o.status == ObligationStatus::Failed)
            .map(|o| (&o.name, &o.phase))
            .collect::<Vec<_>>()
    );
}

/// Fail-closed single-target assertion binding `(owner, exact clause, phase, kind, sat)` on the
/// SAME single `FailureRecord`. Rejects wildcard/suffix/prefix patterns (`::...`, `...::`),
/// bare names, and multi-element Cartesian-product arrays.
fn assert_genuine_rejection(
    label: &str,
    rep: &zil_driver::ProveReport,
    expected_phases: &[&str],
    expected_obligation_ids: &[&str],
    allowed_kinds: &[FailureKind],
) {
    assert_eq!(
        expected_phases.len(),
        1,
        "mutation `{label}` must specify exactly 1 phase in assert_genuine_rejection (use assert_exact_failure for explicit complete alternatives); got {expected_phases:?}"
    );
    assert_eq!(
        expected_obligation_ids.len(),
        1,
        "mutation `{label}` must specify exactly 1 exact clause ID in assert_genuine_rejection (use assert_exact_failure for explicit complete alternatives); got {expected_obligation_ids:?}"
    );
    assert_eq!(
        allowed_kinds.len(),
        1,
        "mutation `{label}` must specify exactly 1 FailureKind in assert_genuine_rejection (use assert_exact_failure for explicit complete alternatives); got {allowed_kinds:?}"
    );
    let expected_phase = expected_phases[0];
    let expected_clause = expected_obligation_ids[0];
    let expected_kind = allowed_kinds[0];
    validate_exact_clause_id(expected_clause);
    assert!(
        is_allowed_property_failure_kind(expected_kind),
        "mutation `{label}` expected kind {expected_kind:?} must be a property rejection or candidate counterexample"
    );

    let proved = rep.proved.as_ref().unwrap_or_else(|| {
        panic!(
            "mutation `{label}` must compile through Layer 1 so Layer 2 rejects the semantic property; diags={:?}",
            rep.diagnostics
        )
    });
    assert_eq!(
        rep.verdict(),
        Some(ProveVerdict::Failed),
        "mutation `{label}` must reach ProveVerdict::Failed (got {:?}); failures={:?}, obligations={:?}",
        rep.verdict(),
        proved.trust_ledger.failures,
        proved.trust_ledger.obligations
    );
    assert!(
        !proved.trust_ledger.obligations.is_empty(),
        "mutation `{label}` produced 0 obligations; cannot count as a genuine rejection"
    );
    assert!(
        !proved.trust_ledger.has_tool_or_infra_failure(),
        "mutation `{label}` encountered solver/tool failure (cannot pass as property refutation!): failures={:?}",
        proved.trust_ledger.failures
    );
    // Single-record evidence binding: owner, exact clause ID, phase, FailureKind, and required
    // `sat` counterexample MUST all come from the SAME SINGLE FailureRecord.
    let matched = proved.trust_ledger.failures.iter().any(|f| {
        let owner_ok = f
            .owner
            .as_deref()
            .is_some_and(|owner| owner_matches_exact_clause(owner, expected_clause));
        let clause_ok = f.clause.as_deref() == Some(expected_clause);
        let phase_ok = f.phase == expected_phase;
        let kind_ok = f.kind == expected_kind && is_allowed_property_failure_kind(f.kind);
        let ce_ok = !matches!(
            f.kind,
            FailureKind::Counterexample | FailureKind::CandidateCounterexample
        ) || f
            .counterexample
            .as_deref()
            .is_some_and(|ce| ce.trim_start().starts_with("sat"));
        owner_ok && clause_ok && phase_ok && kind_ok && ce_ok
    });
    assert!(
        matched,
        "mutation `{label}` did NOT fail on expected exact (owner, clause, phase, kind, sat) on a single FailureRecord! expected phase={expected_phase:?}, clause={expected_clause:?}, kind={expected_kind:?}; actual failures={:?}; failed obligations={:?}",
        proved.trust_ledger.failures,
        proved
            .trust_ledger
            .obligations
            .iter()
            .filter(|o| o.status == ObligationStatus::Failed)
            .map(|o| (&o.name, &o.phase))
            .collect::<Vec<_>>()
    );
}

// ============================================================================
// B1: First-Class Theorems, Trait Laws, K1–K8 Kernel & Hardened Lean 4 Comparator
// ============================================================================

#[test]
fn b1_first_class_theorems_kernel_and_lean_comparator() {
    let lean_dir = unique_temp_dir("zil_b1_lean");

    let src = r#"
#model fn matches_query(x: i64, q: i64) -> bool {
    x >= q
}

#model fn wanted(xs: Seq<i64>, q: i64) -> Seq<i64> {
    xs.filter(x => matches_query(x, q)).map(x => x)
}

#lemma wanted_split(a: Seq<i64>, b: Seq<i64>, q: i64) {
    ensures wanted(a ++ b, q) == wanted(a, q) ++ wanted(b, q)
    #proof {
        induct a {
            base: { refl }
            step: {
                cases matches_query(head, q) {
                    true: { ih(tail) }
                    false: { ih(tail) }
                }
            }
        }
    }
}

pub trait Combiner {
    #model fn view(self^) -> Seq<i64>
    #law assoc(a: Seq<i64>, b: Seq<i64>, c: Seq<i64>): (a ++ b) ++ c == a ++ (b ++ c)
    fn combine(self^, x: i64) -> i64;
}

pub struct Acc {
    pub val: i64,
}

impl Combiner for Acc {
    #model fn view(self^) -> Seq<i64> { [self.val] }
    fn combine(self^, x: i64) -> i64 {
        return self.val +% x;
    }
}

pub fn add_nonneg(a: i64, b: i64) -> i64 {
    return a + b;
}

#spec add_nonneg {
    requires 0 <= a && a <= 1000 && 0 <= b && b <= 1000
    no_trap
    ensures result == a + b
}

pub fn main() -> i64 {
    let c = Acc { val: 40 };
    return c.combine(2);
}
"#;

    let mut opts = ProveCliOptions::default();
    opts.prove = ProveOptions {
        level: VerificationLevel::Smt,
        solver: SmtSolver::Cvc5,
        strict: true,
        export_lean_dir: Some(lean_dir.clone()),
        ..ProveOptions::default()
    };

    let rep = prove_source("b1_theorems", src, None, &opts);
    let proved = rep
        .proved
        .as_ref()
        .unwrap_or_else(|| panic!("proved module: diags={:?}", rep.diagnostics));
    assert_eq!(
        rep.verdict(),
        Some(ProveVerdict::Proved),
        "B1 must prove cleanly under strict cvc5+Alethe; failures={:?}, obligations={:?}",
        proved.trust_ledger.failures,
        proved.trust_ledger.obligations
    );
    assert_eq!(proved.metrics.verifier_adapter_loc, None);
    assert!(
        proved.trust_ledger.kernel_checked_lemmas.len() >= 2,
        "expected wanted_split + Combiner::assoc kernel-checked: {:?}",
        proved.trust_ledger.kernel_checked_lemmas
    );
    assert!(
        !proved.trust_ledger.smt_checked_proofs.is_empty(),
        "expected cvc5+Alethe proof-checked VCs for add_nonneg"
    );
    assert!(
        !proved.exported_lean.is_empty(),
        "expected exported Lean 4 theorem(s)"
    );

    // Check real `.lean` file written to disk and exercise all 5 Lean Comparator checks.
    let thm = &proved.exported_lean[0];
    assert!(thm.file_path.is_file(), "exported .lean file must exist");
    let lean_text = fs::read_to_string(&thm.file_path).expect("read lean file");
    assert!(lean_text.contains("theorem wanted_split"));

    let honest = LeanProofReceipt {
        theorem_name: thm.name.clone(),
        checked_statement: thm.canonical_statement.clone(),
        checked_defs_fp: thm.transitive_defs_fp.clone(),
        checked_file_sha256: thm.lean_source_sha256.clone(),
        used_axioms: vec!["propext".to_owned(), "Quot.sound".to_owned()],
        exit_code: 0,
        executed_lean_binary: true,
    };
    assert!(verify_lean_receipt(thm, &honest).is_ok());

    // Comparator Attack 0a: mismatched theorem name must be rejected.
    let mut wrong_name = honest.clone();
    wrong_name.theorem_name = "different_theorem".to_owned();
    assert!(matches!(
        verify_lean_receipt(thm, &wrong_name),
        Err(ComparatorError::TheoremNameMismatch { .. })
    ));

    // Comparator Attack 0b: unexecuted hand-constructed receipt must be rejected.
    let mut unexecuted = honest.clone();
    unexecuted.executed_lean_binary = false;
    assert!(matches!(
        verify_lean_receipt(thm, &unexecuted),
        Err(ComparatorError::UnverifiedExecution)
    ));

    // Comparator Attacks 1-3: sorryAx, weakened statement, tampered definitions fingerprint.
    let mut with_sorry = honest.clone();
    with_sorry.used_axioms.push("sorryAx".to_owned());
    assert!(matches!(
        verify_lean_receipt(thm, &with_sorry),
        Err(ComparatorError::ForbiddenAxiom { .. })
    ));

    let mut weakened = honest.clone();
    weakened.checked_statement = "True".to_owned();
    assert!(matches!(
        verify_lean_receipt(thm, &weakened),
        Err(ComparatorError::StatementMismatch { .. })
    ));

    let mut bad_fp = honest.clone();
    bad_fp.checked_defs_fp = "0000".to_owned();
    assert!(matches!(
        verify_lean_receipt(thm, &bad_fp),
        Err(ComparatorError::DefinitionFingerprintMismatch { .. })
    ));

    // Deterministic missing-binary fail-closed check (independent of host PATH).
    assert!(matches!(
        run_lean_verifier_with_bin(thm, Some(Path::new("/nonexistent/zil-lean-bin"))),
        Err(ComparatorError::LeanBinaryNotFound { .. })
    ));

    // Live L4 Lean check:
    // - When Lean 4 is installed, prove real self-contained Lean 4 theorems end-to-end and verify
    //   that ONLY the exported lemmas appear in `lean_checked_theorems` while function `#spec`s
    //   remain transparently classified under `smt_checked_proofs`.
    // - When Lean 4 is absent, `--mode lean` MUST return `Incomplete` (never fake `Proved`).
    let l4_lean_dir = unique_temp_dir("zil_b1_l4_real");
    let lean_self_contained = r#"
#model fn positives(xs: Seq<i64>) -> Seq<i64> {
    xs.filter(x => x > 0)
}

#lemma positives_split(a: Seq<i64>, b: Seq<i64>) {
    ensures positives(a ++ b) == positives(a) ++ positives(b)
    #proof {
        induct a {
            base: { refl }
            step: {
                cases head > 0 {
                    true: { ih(tail) }
                    false: { ih(tail) }
                }
            }
        }
    }
}

#lemma add_comm_int(a: i64, b: i64) {
    ensures a + b == b + a
    #proof { smt }
}

pub fn add_nonneg(a: i64, b: i64) -> i64 {
    return a + b;
}

#spec add_nonneg {
    requires 0 <= a && a <= 1000 && 0 <= b && b <= 1000
    no_trap
    ensures result == a + b
}

pub fn main() -> i64 {
    return add_nonneg(20, 22);
}
"#;
    let mut l4_opts = opts.clone();
    l4_opts.prove.level = VerificationLevel::Lean;
    l4_opts.prove.export_lean_dir = Some(l4_lean_dir.clone());
    let l4_rep = prove_source("b1_l4_real", lean_self_contained, None, &l4_opts);
    let l4_proved = l4_rep.proved.as_ref().expect("L4 report");
    if resolve_lean_binary().is_some() {
        assert_eq!(
            l4_rep.verdict(),
            Some(ProveVerdict::Proved),
            "L4 mode with real Lean 4 must prove exported theorems; failures={:?}, obligations={:?}",
            l4_proved.trust_ledger.failures,
            l4_proved.trust_ledger.obligations
        );
        assert_eq!(
            l4_proved.trust_ledger.lean_checked_theorems.len(),
            2,
            "ONLY the 2 exported Lean theorems should be recorded as lean_checked_theorems"
        );
        assert!(
            !l4_proved.trust_ledger.smt_checked_proofs.is_empty(),
            "function #spec obligations remain honestly classified under smt_checked_proofs"
        );
        for rec in &l4_proved.trust_ledger.lean_checked_theorems {
            assert!(
                rec.obligation.starts_with("lean::"),
                "unexpected lean obligation: {}",
                rec.obligation
            );
            assert!(rec.proof_object_checked);
        }
    } else {
        assert!(matches!(
            run_lean_verifier(thm),
            Err(ComparatorError::LeanBinaryNotFound { .. })
        ));
        assert_eq!(
            l4_rep.verdict(),
            Some(ProveVerdict::Incomplete),
            "L4 mode without installed `lean` binary MUST be Incomplete (never fake Proved!)"
        );
        assert!(!l4_rep.is_proved());
    }

    // L4 zero-export check: `--mode lean` on a module with only `#spec` (0 exported lemmas)
    // MUST return `ProveVerdict::Incomplete` (never claim Lean coverage on 0 exported theorems!).
    let spec_only_src = r#"
pub fn inc(x: i64) -> i64 {
    return x + 1;
}
#spec inc {
    requires 0 <= x && x < 100
    no_trap
    ensures result == x + 1
}
pub fn main() -> i64 { return inc(1); }
"#;
    let l4_zero_dir = unique_temp_dir("zil_b1_l4_zero");
    let mut l4_zero_opts = opts.clone();
    l4_zero_opts.prove.level = VerificationLevel::Lean;
    l4_zero_opts.prove.export_lean_dir = Some(l4_zero_dir.clone());
    let l4_zero = prove_source("b1_l4_zero", spec_only_src, None, &l4_zero_opts);
    assert_eq!(
        l4_zero.verdict(),
        Some(ProveVerdict::Incomplete),
        "L4 `--mode lean` with 0 exported Lean theorems MUST return Incomplete!"
    );

    // Comparator Attacks 4 & 5: tampered disk file & deleted disk file must be rejected.
    fs::write(&thm.file_path, "-- tampered\n").expect("tamper lean file");
    assert!(matches!(
        verify_lean_receipt(thm, &honest),
        Err(ComparatorError::ExportedFileTampered { .. })
    ));
    fs::remove_file(&thm.file_path).expect("delete lean file");
    assert!(matches!(
        verify_lean_receipt(thm, &honest),
        Err(ComparatorError::ExportedFileMissing { .. })
    ));

    println!(
        "[B1] PROVED (strict=cvc5+Alethe, lean_installed={}): kernel_lemmas={}, smt_alethe={}, lean_exported={}, lean_checked={}, metrics={:?}",
        resolve_lean_binary().is_some(),
        proved.trust_ledger.kernel_checked_lemmas.len(),
        proved.trust_ledger.smt_checked_proofs.len(),
        proved.exported_lean.len(),
        l4_proved.trust_ledger.lean_checked_theorems.len(),
        proved.metrics
    );

    let _ = fs::remove_dir_all(&lean_dir);
    let _ = fs::remove_dir_all(&l4_lean_dir);
    let _ = fs::remove_dir_all(&l4_zero_dir);
}

#[test]
fn b1_adversarial_kernel_k1_to_k8_and_sidecar_rejections() {
    let mut opts = ProveCliOptions::default();
    opts.prove.level = VerificationLevel::Smt;
    opts.prove.solver = SmtSolver::Z3;

    // Applying an unrelated lemma MUST NOT prove `ensures false`.
    let unrelated_apply = r#"
#lemma identity(x: i64) {
    ensures x == x
    #proof { refl }
}
#lemma unrelated(x: i64) {
    ensures false
    #proof { apply identity(x) }
}
pub fn main() -> i64 { return 0; }
"#;
    let r = prove_source("unrelated_apply", unrelated_apply, None, &opts);
    assert_exact_failure(
        "unrelated_apply",
        &r,
        &[ExpectedFailureRule {
            owner: "unrelated",
            clause: "lemma::unrelated",
            phase: "proof-kernel",
            kind: FailureKind::KernelViolation,
        }],
    );

    // Multi-ensures: second `ensures false` MUST NOT be dropped.
    let multi_ensures = r#"
#lemma two_ensures(x: i64) {
    ensures x == x
    ensures false
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    let r_multi = prove_source("multi_ensures", multi_ensures, None, &opts);
    assert_exact_failure(
        "multi_ensures",
        &r_multi,
        &[ExpectedFailureRule {
            owner: "two_ensures",
            clause: "lemma::two_ensures",
            phase: "proof-kernel",
            kind: FailureKind::KernelViolation,
        }],
    );

    // `calc` chain with mismatched endpoints MUST be rejected.
    let bad_calc = r#"
#lemma bad_calc(x: i64, y: i64) {
    ensures x == y
    #proof { calc { x == x } }
}
pub fn main() -> i64 { return 0; }
"#;
    let r_calc = prove_source("bad_calc", bad_calc, None, &opts);
    let calc_proved = r_calc.proved.as_ref().expect("bad_calc compiles Layer 1");
    assert_eq!(
        r_calc.verdict(),
        Some(ProveVerdict::Incomplete),
        "mutation `bad_calc` (inapplicable/malformed calc proof step) must reach ProveVerdict::Incomplete (never Refuted); failures={:?}",
        calc_proved.trust_ledger.failures
    );
    assert!(
        calc_proved.trust_ledger.failures.iter().any(|f| {
            f.owner.as_deref() == Some("bad_calc")
                && f.clause.as_deref() == Some("lemma::bad_calc")
                && f.phase == "proof-kernel"
                && f.kind == FailureKind::ProofCheckRejected
        }),
        "bad_calc must record ProofCheckRejected on lemma::bad_calc: {:?}",
        calc_proved.trust_ledger.failures
    );

    // K2: Non-terminating self-recursion MUST be rejected.
    let k2_loop = r#"
#lemma impossible() -> Proof<False> {
    ensures false
    #proof {
        apply impossible()
    }
}
pub fn main() -> i64 { return 0; }
"#;
    let r_k2_loop = prove_source("k2_loop", k2_loop, None, &opts);
    assert_exact_failure(
        "k2_loop",
        &r_k2_loop,
        &[ExpectedFailureRule {
            owner: "impossible",
            clause: "lemma::impossible",
            phase: "proof-kernel",
            kind: FailureKind::KernelViolation,
        }],
    );

    // F4: Old invalid B1 fragment (`x.id` on `i64` + undeclared `matches_query`) MUST be rejected as SpecOrInputError!
    let b1_invalid_model = r#"
#model fn wanted(xs: Seq<i64>, q: i64) -> Seq<i64> {
    xs.filter(x => matches_query(x, q)).map(x => x.id)
}
#lemma bad_split(a: Seq<i64>, b: Seq<i64>, q: i64) {
    ensures wanted(a ++ b, q) == wanted(a, q) ++ wanted(b, q)
    #proof {
        induct a {
            base: { refl }
            step: {
                cases matches_query(head, q) {
                    true: { ih(tail) }
                    false: { ih(tail) }
                }
            }
        }
    }
}
pub fn main() -> i64 { return 0; }
"#;
    let r_b1_invalid = prove_source("b1_invalid_model", b1_invalid_model, None, &opts);
    assert_eq!(
        r_b1_invalid.verdict(),
        Some(ProveVerdict::Failed),
        "old invalid B1 model (`x.id` on `i64` + undeclared `matches_query`) MUST fail"
    );
    let p_b1_invalid = r_b1_invalid.proved.as_ref().expect("proved report");
    assert_eq!(
        p_b1_invalid
            .trust_ledger
            .verdict_for_policy(zil_driver::ProofPolicy::Smt),
        ProveVerdict::SpecError,
        "old invalid B1 model MUST classify as SpecError: {:?}",
        p_b1_invalid.trust_ledger.failures
    );
    assert!(
        p_b1_invalid.trust_ledger.failures.iter().any(|f| {
            f.owner.as_deref() == Some("wanted")
                && f.clause.as_deref() == Some("model_wf::wanted")
                && f.phase == "model-wf"
                && f.kind == FailureKind::SpecOrInputError
        }),
        "expected model-wf SpecOrInputError on `wanted`: {:?}",
        p_b1_invalid.trust_ledger.failures
    );

    // K2: Non-decreasing induction hypothesis `ih(a)` instead of `ih(tail)` MUST be rejected.
    let k2_bad_ih = r#"
#model fn matches_query(x: i64, q: i64) -> bool {
    x >= q
}
#model fn wanted(xs: Seq<i64>, q: i64) -> Seq<i64> {
    xs.filter(x => matches_query(x, q)).map(x => x)
}
#lemma bad_split(a: Seq<i64>, b: Seq<i64>, q: i64) {
    ensures wanted(a ++ b, q) == wanted(a, q) ++ wanted(b, q)
    #proof {
        induct a {
            base: { refl }
            step: { ih(a) }
        }
    }
}
pub fn main() -> i64 { return 0; }
"#;
    let r_k2_ih = prove_source("k2_bad_ih", k2_bad_ih, None, &opts);
    assert_exact_failure(
        "k2_bad_ih",
        &r_k2_ih,
        &[ExpectedFailureRule {
            owner: "bad_split",
            clause: "lemma::bad_split",
            phase: "proof-kernel",
            kind: FailureKind::KernelViolation,
        }],
    );

    // K3, K5, K6, K7 checks.
    assert!(check_k3_strict_positivity("Bad", &["(Bad -> Prop)"]).is_err());

    let mut tracker = StateVersionTracker::default();
    let _v0 = tracker.bind_proof("p_sorted", "xs");
    assert!(tracker.check_proof_fresh("p_sorted").is_ok());
    tracker.record_mutation("xs");
    assert!(tracker.check_proof_fresh("p_sorted").is_err());

    let k6_cycle = r#"
#lemma lem_a(x: i64) {
    ensures x == x
    #proof { apply lem_b(x) }
}
#lemma lem_b(x: i64) {
    ensures x == x
    #proof { apply lem_a(x) }
}
pub fn main() -> i64 { return 0; }
"#;
    let r_k6 = prove_source("k6_cycle", k6_cycle, None, &opts);
    assert_exact_failure(
        "k6_cycle",
        &r_k6,
        &[ExpectedFailureRule {
            owner: "k6_cycle",
            clause: "proof_kernel::k6_cycle",
            phase: "proof-kernel",
            kind: FailureKind::KernelViolation,
        }],
    );

    let k7_dup = r#"
#ghost linear struct FdPerm {
    fd: i32,
}
pub fn sneaky(x: i64, ghost p: Proof<FdPerm>) -> i64 {
    return x;
}
pub fn main() -> i64 { return sneaky(1, ghost 0); }
"#;
    let r_k7 = prove_source("k7_dup", k7_dup, None, &opts);
    assert_exact_failure(
        "k7_dup",
        &r_k7,
        &[ExpectedFailureRule {
            owner: "k7_dup",
            clause: "proof_kernel::k7_dup",
            phase: "proof-kernel",
            kind: FailureKind::KernelViolation,
        }],
    );

    // Sidecar orphan rule & `#axiom` prohibition.
    let base_src = "pub fn local_fn(x: i64) -> i64 { return x; }\npub fn main() -> i64 { return local_fn(1); }\n";
    let orphan_sidecar = "#spec foreign_mod.other_fn { ensures result == 0 }\n";
    let r_orphan = prove_source("orphan_test", base_src, Some(orphan_sidecar), &opts);
    assert_eq!(r_orphan.status, ResultCategory::SafeReject);
    assert!(r_orphan.proved.is_none());
    assert!(
        r_orphan
            .diagnostics
            .iter()
            .any(|d| d.code == "E-PROVE-SIDECAR"),
        "expected E-PROVE-SIDECAR on orphan sidecar, got {:?}",
        r_orphan.diagnostics
    );
    let axiom_sidecar = "#axiom sneaky_ax { ensures false }\n";
    let r_axiom = prove_source("axiom_sidecar_test", base_src, Some(axiom_sidecar), &opts);
    assert_eq!(r_axiom.status, ResultCategory::SafeReject);
    assert!(r_axiom.proved.is_none());
    assert!(
        r_axiom
            .diagnostics
            .iter()
            .any(|d| d.code == "E-PROVE-SIDECAR"),
        "expected E-PROVE-SIDECAR on axiom sidecar, got {:?}",
        r_axiom.diagnostics
    );

    // Content-level SpecIR fidelity: mutating an `ensures` expression with identical counts MUST fail.
    let unit = zil_base::SourceUnit::new(
        zil_base::FileId(0),
        zil_base::ModuleId(0),
        "fid.zil".to_owned(),
        "pub fn f(x: i64) -> i64 { return x; }\n#spec f { ensures result == x }\n".to_owned(),
    );
    let parsed = zil_syntax::parse_with_limits(&unit, &zil_base::Limits::default())
        .into_result()
        .expect("parse");
    let mut lowered = lower_spec_module("fid", &parsed, &[]).expect("lower");
    assert!(check_spec_fidelity(&parsed, &[], &lowered).is_ok());
    lowered.specs[0].clauses[0] =
        zil_syntax::formal::FormalClause::Ensures(zil_syntax::formal::FormalExpr::Bool(false));
    assert!(
        check_spec_fidelity(&parsed, &[], &lowered).is_err(),
        "SpecIR content fidelity MUST reject mutated proposition with identical counts!"
    );

    // Fail-closed TrustLedger: Truncated / Unknown / Unsupported / Unproved NEVER clean.
    for bad_status in [
        ObligationStatus::Truncated,
        ObligationStatus::Unknown,
        ObligationStatus::Unsupported,
        ObligationStatus::Unproved,
    ] {
        let mut ledger = TrustLedger::default();
        ledger.record_obligation("test_ob", "test", bad_status, "incomplete", None);
        assert!(ledger.failures.is_empty());
        assert!(
            !ledger.is_clean(),
            "TrustLedger with {bad_status:?} and 0 failures MUST NOT be clean!"
        );
        assert_eq!(
            ledger.verdict(VerificationLevel::Smt, false),
            ProveVerdict::Incomplete
        );
    }

    // Semantic Alethe: invalid resolution (`x = 1`, `x >= 0` -> `(cl)`) MUST be rejected.
    let invalid_alethe = r#"
(assume a0 (= x 1))
(assume a1 (>= x 0))
(step t1 (cl) :rule resolution :premises (a0 a1))
"#;
    assert!(
        zil_prove::alethe::verify_alethe_proof(
            invalid_alethe,
            &["(= x 1)".to_owned(), "(>= x 0)".to_owned()]
        )
        .is_err(),
        "invalid Alethe resolution MUST be rejected!"
    );
}

// ============================================================================
// B2: Native ArithCert + Dual Vec.at_mut Swap & Proof<P> Authorization Isolation
// ============================================================================

#[test]
fn b2_native_arith_cert_dual_vec_at_mut_and_proof_isolation() {
    let dir = unique_temp_dir("zil_b2_native");

    // 1. Multi-step comparison chains (`0 <= i && i < k && k <= j && j < v.len()` and
    //    4-way `0 <= i && i < a && a <= b && b < j && j < v.len()`) compiled to a real
    //    native executable and executed.
    let src = r#"
fn swap_chained(v: Vec<i64>~, i: i64, k: i64, j: i64) {
    if 0 <= i && i < k && k <= j && j < v.len() {
        let a = v.at_mut(i);
        let b = v.at_mut(j);
        let tmp = a.*;
        a.* = b.*;
        b.* = tmp;
    }
}

fn swap_four_way(v: Vec<i64>~, i: i64, m1: i64, m2: i64, j: i64) {
    if 0 <= i && i < m1 && m1 <= m2 && m2 < j && j < v.len() {
        let a = v.at_mut(i);
        let b = v.at_mut(j);
        let tmp = a.*;
        a.* = b.*;
        b.* = tmp;
    }
}

pub fn main() -> i64 {
    var v: Vec<i64> = Vec.new();
    v.push(10);
    v.push(20);
    v.push(30);
    v.push(40);
    swap_chained(v~, 0, 2, 3);
    swap_four_way(v~, 1, 2, 2, 3);
    swap_chained(v~, 1, 2, 2);
    if v.at(0).* == 40 && v.at(1).* == 30 && v.at(2).* == 10 && v.at(3).* == 20 {
        return 42;
    }
    return 1;
}
"#;
    let src_path = dir.join("swap_native.zil");
    let bin_path = exe_path(&dir, "swap_native_bin");
    fs::write(&src_path, src).expect("write swap_native.zil");

    let mut opts = CompileOptions::default();
    opts.backend = NativeBackend::Clang;
    opts.stop_after = Stage::Build;
    opts.output = Some(bin_path.clone());

    let report = compile_path(&src_path, &opts);
    assert_eq!(
        report.status,
        ResultCategory::Success,
        "B2 native build with ArithCert dual Vec.at_mut must succeed: {:?}",
        report.diagnostics
    );
    let run_status = Command::new(&bin_path)
        .status()
        .expect("execute swap_native_bin");
    assert_eq!(
        run_status.code(),
        Some(42),
        "native swap_chained + swap_four_way binary must return exact swapped exit code 42"
    );

    // 1b. Wrapping arithmetic soundness: because `zil-backend-llvm` lowers `Mul`/`Sub` as
    //     two's-complement wrapping arithmetic without overflow traps, Layer 1 MUST NOT assume
    //     non-wrapping `Z` linear equalities for `2 * i - 2 * j <= -1`!
    let wrapping_scaled = r#"
fn swap_wrapping_scaled(v: Vec<i64>~, i: i64, j: i64) {
    if 0 <= i && 0 <= j && i < v.len() && j < v.len() && 2 * i - 2 * j <= -1 {
        let a = v.at_mut(i);
        let b = v.at_mut(j);
        let tmp = a.*;
        a.* = b.*;
        b.* = tmp;
    }
}
pub fn main() -> i64 { return 0; }
"#;
    let wrapping_path = dir.join("wrapping_scaled.zil");
    fs::write(&wrapping_path, wrapping_scaled).expect("write wrapping_scaled.zil");
    let mut check_opts = CompileOptions::default();
    check_opts.stop_after = Stage::Verify;
    assert_eq!(
        compile_path(&wrapping_path, &check_opts).status,
        ResultCategory::SafeReject,
        "Layer 1 MUST conservatively reject unchecked wrapping `2 * i - 2 * j <= -1`!"
    );

    // 2. Security boundary: `Proof<i != j>` MUST NEVER authorize Layer-1 dual `Vec.at_mut`.
    let bypass_attempt = r#"
fn try_bypass(v: Vec<i64>~, i: i64, j: i64, ghost distinct: Proof<i != j>) {
    let a = v.at_mut(i);
    let b = v.at_mut(j);
    let tmp = a.*;
    a.* = b.*;
    b.* = tmp;
}
pub fn main() -> i64 {
    var v: Vec<i64> = Vec.new();
    v.push(1);
    v.push(2);
    try_bypass(v~, 0, 1, ghost 0);
    return 0;
}
"#;
    let bypass_path = dir.join("bypass.zil");
    fs::write(&bypass_path, bypass_attempt).expect("write bypass.zil");
    assert_eq!(
        compile_path(&bypass_path, &check_opts).status,
        ResultCategory::SafeReject,
        "Layer 1 MUST reject dual Vec.at_mut when only Layer-2 Proof<i != j> is supplied!"
    );

    // 3. Reassignment aliasing soundness (`var d = 0; let s = 1; let x = s + d; d = s`):
    //    `d == x == 1` at runtime; Layer 1 MUST reject dual `v.at_mut(d)` / `v.at_mut(x)`.
    let alias_repro = r#"
fn alias_reassign(v: Vec<i64>~) {
    var d: i64 = 0;
    let s: i64 = 1;
    let x: i64 = s + d;
    d = s;
    let a = v.at_mut(d);
    let b = v.at_mut(x);
    a.* = 10;
    b.* = 20;
}
pub fn main() -> i64 { return 0; }
"#;
    let alias_path = dir.join("alias_repro.zil");
    fs::write(&alias_path, alias_repro).expect("write alias_repro.zil");
    assert_eq!(
        compile_path(&alias_path, &check_opts).status,
        ResultCategory::SafeReject,
        "Layer 1 MUST reject unsound dual Vec.at_mut after `x = s + d; d = s`!"
    );

    println!(
        "[B2] PASS: native swap_chained + swap_four_way executed -> exit=42; wrapping 2*i-2*j, Proof<i != j> bypass, AND reassignment aliasing ALL REJECTED by Layer 1"
    );
    let _ = fs::remove_dir_all(&dir);
}

// ============================================================================
// B3: Real `examples/mainline/zui-vlist/` Benchmark + 18 Real Source Mutations
// ============================================================================

const ZUI_SEARCH_ZILP: &str = r#"
#model fn wanted(xs: Seq<CatalogItem>, q: String) -> Seq<i64> {
    xs.filter(x => matches_query(x, q)).map(x => x.id)
}

#lemma wanted_split(a: Seq<CatalogItem>, b: Seq<CatalogItem>, q: String) {
    ensures wanted(a ++ b, q) == wanted(a, q) ++ wanted(b, q)
    #proof {
        induct a {
            base: { refl }
            step: {
                cases matches_query(head, q) {
                    true: { ih(tail) }
                    false: { ih(tail) }
                }
            }
        }
    }
}

#protocol OrderedChunks(gen: u64, expected: Seq<i64>, success: bool, abort: bool) {
    var delivered = Seq.empty()
    var finished = false
    var rejected = false
    after[phase=all] on_chunk(g, xs, last) -> ok {
        assert g == gen
        assert !finished && !rejected
        if ok {
            delivered = delivered ++ xs
            assert delivered.is_prefix_of(expected)
            if last {
                assert delivered == expected
                finished = true
            }
        } else {
            rejected = true
        }
    }
    ensures delivered.is_prefix_of(expected)
    ensures success == finished
    ensures success ==> delivered == expected
    ensures !success ==> abort
    ensures_cancel delivered.is_prefix_of(expected) && !finished
}

#spec has_item_prefix_digits {
    no_trap
}

#spec run_chunked_search {
    stable catalog.items
    let want = old(wanted(catalog.items.seq(), req.query))
    ensures on_chunk satisfies OrderedChunks(
        gen: old(req.gen),
        expected: want,
        success: result,
        abort: cancelled || inactive || rejected
    )
    ensures_cancel contribution(metrics.tasks_cancelled) == 1
}
"#;

const ZUI_EVENT_LOOP_ZILP: &str = r#"
#spec apply_search_update {
    ensures result == old(self.is_gen_active(gen))
    ensures self.matches.seq() == old(self.matches.seq()) ++ (if result { old(batch.seq()) } else { [] })
    ensures self.searching == (old(self.searching) && !(result && done))
    ensures self.stale_discarded == old(self.stale_discarded) + (if result { 0 } else { 1 })
    ensures self.query_gen == old(self.query_gen)
    ensures self.closing == old(self.closing)
}
"#;

fn prepare_patched_zui_dir(prefix: &str) -> PathBuf {
    let zui_dir = repo_root().join("examples/mainline/zui-vlist");
    let tmp = unique_temp_dir(prefix);
    copy_dir_files(&zui_dir, &tmp);

    let search_path = tmp.join("search.zil");
    let orig_search = fs::read_to_string(&search_path).expect("read copied search.zil");
    let patched_search = orig_search
        .replace(
            "if label_bytes.len() < 5 + digits.len() {",
            "if label_bytes.len() < 5 || label_bytes.len() - 5 < digits.len() {",
        )
        .replace(
            "    while cursor < total {",
            "    if total == 0 {\n        var empty_batch: Vec<i64> = Vec.new();\n        if !on_chunk(gen, empty_batch, true) {\n            aborted = true;\n            return false;\n        }\n        return true;\n    }\n\n    while cursor < total {",
        );
    assert_ne!(orig_search, patched_search, "both ZUI fixes must apply");
    fs::write(&search_path, patched_search).expect("write patched search.zil");
    fs::write(tmp.join("search.zilp"), ZUI_SEARCH_ZILP).expect("write search.zilp");
    fs::write(tmp.join("event_loop.zilp"), ZUI_EVENT_LOOP_ZILP).expect("write event_loop.zilp");
    tmp
}

fn run_zui_source_mutation_raw(
    patched_dir: &Path,
    label: &str,
    rel_file: &str,
    mutate: impl FnOnce(&str) -> String,
) -> zil_driver::ProveReport {
    let mdir = unique_temp_dir(&format!("zil_b3_mut_{label}"));
    copy_dir_files(patched_dir, &mdir);
    let target_file = mdir.join(rel_file);
    let orig = fs::read_to_string(&target_file).expect("read target file for mutation");
    let mutated = mutate(&orig);
    assert_ne!(
        orig, mutated,
        "mutation `{label}` must actually modify `{rel_file}`"
    );
    fs::write(&target_file, mutated).expect("write mutated file");

    let mut opts = ProveCliOptions::default();
    opts.prove = ProveOptions {
        level: VerificationLevel::Smt,
        bounded_steps: 12,
        solver: SmtSolver::Z3,
        strict: false,
        export_lean_dir: None,
        require_empty_catalog_done: true,
        ..ProveOptions::default()
    };
    let rep = prove_path(&mdir.join("main.zil"), &opts);
    let _ = fs::remove_dir_all(&mdir);
    rep
}

fn run_zui_source_mutation(
    patched_dir: &Path,
    label: &str,
    rel_file: &str,
    expected_phases: &[&str],
    expected_obligations: &[&str],
    allowed_kinds: &[FailureKind],
    mutate: impl FnOnce(&str) -> String,
) -> zil_driver::ProveReport {
    let rep = run_zui_source_mutation_raw(patched_dir, label, rel_file, mutate);
    assert_genuine_rejection(
        label,
        &rep,
        expected_phases,
        expected_obligations,
        allowed_kinds,
    );
    rep
}

fn run_zui_source_mutation_exact(
    patched_dir: &Path,
    label: &str,
    rel_file: &str,
    expected_rules: &[ExpectedFailureRule],
    mutate: impl FnOnce(&str) -> String,
) -> zil_driver::ProveReport {
    let rep = run_zui_source_mutation_raw(patched_dir, label, rel_file, mutate);
    assert_exact_failure(label, &rep, expected_rules);
    rep
}

#[test]
fn b3_real_zui_bug_detection_and_patched_strict_alethe_proof() {
    let zui_dir = repo_root().join("examples/mainline/zui-vlist");
    let zui_main = zui_dir.join("main.zil");
    assert!(zui_main.is_file(), "real zui-vlist/main.zil must exist");

    // Part A: Same-obligation baseline on unmodified real ZUI copy with identical `.zilp` sidecars.
    let unpatched_tmp = unique_temp_dir("zil_b3_unpatched_same_obs");
    copy_dir_files(&zui_dir, &unpatched_tmp);
    fs::write(unpatched_tmp.join("search.zilp"), ZUI_SEARCH_ZILP).expect("write search.zilp");
    fs::write(unpatched_tmp.join("event_loop.zilp"), ZUI_EVENT_LOOP_ZILP)
        .expect("write event_loop.zilp");

    let mut strict_opts = ProveCliOptions::default();
    strict_opts.prove = ProveOptions {
        level: VerificationLevel::Smt,
        bounded_steps: 12,
        solver: SmtSolver::Cvc5,
        strict: true,
        export_lean_dir: None,
        require_empty_catalog_done: true,
        ..ProveOptions::default()
    };

    let raw_rep = prove_path(&unpatched_tmp.join("main.zil"), &strict_opts);
    let raw_proved = raw_rep.proved.as_ref().expect("unpatched ZUI report");
    assert_exact_failure(
        "b3_unpatched_prefix_overflow",
        &raw_rep,
        &[ExpectedFailureRule {
            owner: "search.has_item_prefix_digits",
            clause: "no_trap::search.has_item_prefix_digits::bb0_i4_Add",
            phase: "no-trap-arith",
            kind: FailureKind::Counterexample,
        }],
    );
    assert_exact_failure(
        "b3_unpatched_empty_catalog",
        &raw_rep,
        &[ExpectedFailureRule {
            owner: "search.run_chunked_search",
            clause: "spec_clause::search.run_chunked_search::protocol::OrderedChunks::ensures_1",
            phase: "async-protocol",
            kind: FailureKind::Counterexample,
        }],
    );
    let unpatched_loc = raw_proved.metrics.program_loc;
    assert!(
        unpatched_loc > 1000,
        "unmodified ZUI program_loc should reflect full project source, got {unpatched_loc}"
    );
    println!(
        "[B3-A] Unmodified real ZUI (same L3 --strict obligations, program_loc={}): CAUGHT search.zil:54 overflow + empty_catalog_completion ({} failures in {}ms)",
        raw_proved.metrics.program_loc,
        raw_proved.trust_ledger.failures.len(),
        raw_proved.metrics.prove_ms
    );
    let _ = fs::remove_dir_all(&unpatched_tmp);

    // Part B: Patched temp copy of real ZUI (`examples/mainline/zui-vlist/` stays untouched) +
    //         exact same `.zilp` sidecars under FULL L3 `--strict` (cvc5 + semantic Alethe).
    let tmp = prepare_patched_zui_dir("zil_b3_patched_zui");

    let patched_main = tmp.join("main.zil");
    let patched_rep = prove_path(&patched_main, &strict_opts);
    let patched_proved = patched_rep.proved.as_ref().expect("patched ZUI report");
    assert_eq!(
        patched_rep.verdict(),
        Some(ProveVerdict::ProvedWithAssumptions),
        "Patched ZUI with .zilp sidecars MUST pass full L3 --strict (semantic Alethe, with disclosed open stable catalog.items)! failures={:?}, incomplete={:?}",
        patched_proved.trust_ledger.failures,
        patched_proved
            .trust_ledger
            .obligations
            .iter()
            .filter(|o| o.status.is_unproved_or_incomplete())
            .collect::<Vec<_>>()
    );
    assert_eq!(patched_rep.sidecar_files.len(), 2);
    assert!(
        patched_proved.trust_ledger.smt_checked_proofs.len() >= 15,
        "expected >= 15 semantic Alethe proof-checked VCs (no_trap + producer + consumer side-effects/invariants), got {}",
        patched_proved.trust_ledger.smt_checked_proofs.len()
    );
    assert_eq!(patched_proved.trust_ledger.smt_trusted_vcs.len(), 0);
    assert_eq!(
        patched_proved
            .trust_ledger
            .count_by_status(ObligationStatus::Truncated),
        0
    );
    assert_eq!(
        patched_proved
            .trust_ledger
            .count_by_status(ObligationStatus::Unsupported),
        0
    );
    assert_eq!(
        patched_proved.metrics.program_loc,
        unpatched_loc + 8,
        "patched ZUI program_loc must grow by exactly the 8 non-empty patch lines (never subtracting .zilp!)"
    );
    assert_eq!(
        patched_proved.metrics.verifier_adapter_loc, None,
        "runtime ProveMetrics must leave verifier_adapter_loc unmeasured (verified by static audit)"
    );
    assert_eq!(patched_proved.metrics.unproved_obligations, 0);

    // Normal `zil check` ignores `.zilp` and succeeds cleanly.
    let mut normal_check = CompileOptions::default();
    normal_check.stop_after = Stage::Verify;
    assert_eq!(
        compile_path(&patched_main, &normal_check).status,
        ResultCategory::Success
    );

    println!(
        "[B3-B] Patched ZUI PROVED (L3 --strict semantic Alethe): kernel_lemmas={}, alethe_checked={}, metrics={:?}",
        patched_proved.trust_ledger.kernel_checked_lemmas.len(),
        patched_proved.trust_ledger.smt_checked_proofs.len(),
        patched_proved.metrics
    );

    // Part C1: Producer real `.zil` source mutations + defer delivery checks + scoped stability.
    // 1. Remove empty-catalog guard in `search.zil` -> violates `OrderedChunks::ensures_1` (`success == finished`)
    run_zui_source_mutation_exact(
        &tmp,
        "no_empty_done",
        "search.zil",
        &[ExpectedFailureRule {
            owner: "search.run_chunked_search",
            clause: "spec_clause::search.run_chunked_search::protocol::OrderedChunks::ensures_1",
            phase: "async-protocol",
            kind: FailureKind::Counterexample,
        }],
        |s| {
            s.replace(
                "    if total == 0 {\n        var empty_batch: Vec<i64> = Vec.new();\n        if !on_chunk(gen, empty_batch, true) {\n            aborted = true;\n            return false;\n        }\n        return true;\n    }\n\n",
                "",
            )
        },
    );
    // 2. Wrong generation in `is_gen_active(gen + 1u64)` in `search.zil` -> violates `OrderedChunks::ensures_3` (`!success ==> abort`)
    run_zui_source_mutation_exact(
        &tmp,
        "wrong_gen_check",
        "search.zil",
        &[ExpectedFailureRule {
            owner: "search.run_chunked_search",
            clause: "spec_clause::search.run_chunked_search::protocol::OrderedChunks::ensures_3",
            phase: "async-protocol",
            kind: FailureKind::CandidateCounterexample,
        }],
        |s| s.replacen("is_gen_active(gen)", "is_gen_active(gen + 1u64)", 1),
    );
    // 3. Remove `if cursor < total` guard before `yield_now()` (allows cancel AFTER done=true!) -> violates `OrderedChunks::ensures_cancel_0`
    run_zui_source_mutation_exact(
        &tmp,
        "cancel_after_done",
        "search.zil",
        &[ExpectedFailureRule {
            owner: "search.run_chunked_search",
            clause: "spec_clause::search.run_chunked_search::protocol::OrderedChunks::ensures_cancel_0",
            phase: "async-protocol",
            kind: FailureKind::CandidateCounterexample,
        }],
        |s| {
            s.replace(
                "        if cursor < total {\n            yield_now();",
                "        if total >= 0 {\n            yield_now();",
            )
        },
    );
    // 4a. Rogue extra `on_chunk` inside `defer { ... }` in real ZUI `search.zil`:
    //     Layer-1 async checker rejects suspending `dyn Fn` inside `defer` (`E-LOOP-CONTROL`).
    {
        let mdir = unique_temp_dir("zil_b3_mut_defer_l1");
        copy_dir_files(&tmp, &mdir);
        let sp = mdir.join("search.zil");
        let s = fs::read_to_string(&sp).expect("read search.zil");
        let mutated = s.replace(
            "        metrics.tasks_finished += 1;\n    }",
            "        let _ = on_chunk(gen, Vec.new(), false);\n        metrics.tasks_finished += 1;\n    }",
        );
        assert_ne!(s, mutated);
        fs::write(&sp, mutated).expect("write mutated search.zil");
        let rep = prove_path(&mdir.join("main.zil"), &strict_opts);
        assert!(
            rep.proved.is_none() && rep.diagnostics.iter().any(|d| d.code == "E-LOOP-CONTROL"),
            "suspending `on_chunk` in `defer` must be rejected by Layer 1 E-LOOP-CONTROL; diags={:?}",
            rep.diagnostics
        );
        let _ = fs::remove_dir_all(&mdir);
    }
    // 4b. Real `.zil` source mutation with a `with sync` `on_chunk` called inside `defer`
    //     (passes Layer 1 cleanly, MUST be rejected by Layer 2 protocol enforcement on `assert !finished && !rejected`).
    {
        let sync_defer_src = r#"
fn on_chunk(gen: u64, batch: Vec<i64>, done: bool) -> bool with sync {
    return gen > 0u64 && done && batch.len() >= 0;
}

pub fn run_chunked_search(gen: u64) -> bool {
    defer {
        let _ = on_chunk(gen, Vec.new(), false);
    }
    let b: Vec<i64> = Vec.new();
    if !on_chunk(gen, b, true) {
        return false;
    }
    return true;
}

pub fn main() -> i64 {
    let _ = run_chunked_search(1u64);
    return 0;
}
"#;
        let sync_defer_zilp = r#"
#protocol SimpleStream(gen: u64, expected: Seq<i64>, success: bool, abort: bool) {
    var delivered = Seq.empty()
    var finished = false
    var rejected = false
    after[phase=all] on_chunk(g, xs, last) -> ok {
        assert g == gen
        assert !finished && !rejected
        if ok {
            delivered = delivered ++ xs
            if last { finished = true }
        } else {
            rejected = true
        }
    }
    ensures success == finished
}
#spec run_chunked_search {
    ensures on_chunk satisfies SimpleStream(gen: old(gen), expected: [], success: result, abort: rejected)
}
"#;
        let rep = prove_source(
            "b3_sync_defer_on_chunk",
            sync_defer_src,
            Some(sync_defer_zilp),
            &strict_opts,
        );
        assert_exact_failure(
            "b3_sync_defer_on_chunk",
            &rep,
            &[ExpectedFailureRule {
                owner: "run_chunked_search",
                clause: "spec_clause::run_chunked_search::protocol::SimpleStream::after_on_chunk::assert_1",
                phase: "async-protocol",
                kind: FailureKind::Counterexample,
            }],
        );
    }
    // 5. Corrupt inner loop element `batch.push(item.id)` -> `batch.push(0)` in `search.zil`
    //    Violates `OrderedChunks::after_on_chunk::assert_2` (`delivered.is_prefix_of(expected)`).
    run_zui_source_mutation_exact(
        &tmp,
        "corrupt_batch_push",
        "search.zil",
        &[ExpectedFailureRule {
            owner: "search.run_chunked_search",
            clause: "spec_clause::search.run_chunked_search::protocol::OrderedChunks::after_on_chunk::assert_2",
            phase: "async-protocol",
            kind: FailureKind::CandidateCounterexample,
        }],
        |s| s.replace("batch.push(item.id);", "batch.push(0);"),
    );
    // 6. Ignore rejected `on_chunk` return value in `search.zil`
    //    Violates `OrderedChunks::after_on_chunk::assert_1` (`!finished && !rejected`).
    run_zui_source_mutation_exact(
        &tmp,
        "ignore_on_chunk_reject",
        "search.zil",
        &[ExpectedFailureRule {
            owner: "search.run_chunked_search",
            clause: "spec_clause::search.run_chunked_search::protocol::OrderedChunks::after_on_chunk::assert_1",
            phase: "async-protocol",
            kind: FailureKind::CandidateCounterexample,
        }],
        |s| {
            s.replace(
                "        if !on_chunk(gen, batch, is_done) {\n            aborted = true;\n            return false;\n        }",
                "        let _ = on_chunk(gen, batch, is_done);",
            )
        },
    );
    // 7. Trivial `return false` producer in `search.zil` -> violates `OrderedChunks::ensures_3` (`!success ==> abort`)
    run_zui_source_mutation_exact(
        &tmp,
        "trivial_return_false",
        "search.zil",
        &[ExpectedFailureRule {
            owner: "search.run_chunked_search",
            clause: "spec_clause::search.run_chunked_search::protocol::OrderedChunks::ensures_3",
            phase: "async-protocol",
            kind: FailureKind::Counterexample,
        }],
        |s| {
            s.replace(
                "    if total == 0 {",
                "    return false;\n    if total == 0 {",
            )
        },
    );

    // Scoped 2-Step Domain Stability check: unrelated `stable` and same-leaf `stable other.items`
    // must both be rejected; matching `stable catalog.items` accepted.
    let mut read_scopes = BTreeSet::new();
    read_scopes.insert("@r0.catalog.items".to_owned());
    let mut host_writes = BTreeSet::new();
    host_writes.insert("@r0.catalog.items".to_owned());

    let fp_none = DomainReadFootprint {
        function: "run_chunked_search".to_owned(),
        read_scopes: read_scopes.clone(),
        has_suspend_point: true,
        explicit_stable_clauses: Vec::new(),
    };
    assert!(check_domain_stability(&fp_none, &host_writes).is_err());

    let fp_unrelated = DomainReadFootprint {
        function: "run_chunked_search".to_owned(),
        read_scopes: read_scopes.clone(),
        has_suspend_point: true,
        explicit_stable_clauses: vec!["unrelated_obj.other_field".to_owned()],
    };
    assert!(
        check_domain_stability(&fp_unrelated, &host_writes).is_err(),
        "unrelated `stable` declaration MUST NOT bypass conflicting `@r0.catalog.items` stability!"
    );

    let fp_same_leaf_other_obj = DomainReadFootprint {
        function: "run_chunked_search".to_owned(),
        read_scopes: read_scopes.clone(),
        has_suspend_point: true,
        explicit_stable_clauses: vec!["other.items".to_owned()],
    };
    assert!(
        check_domain_stability(&fp_same_leaf_other_obj, &host_writes).is_err(),
        "`stable other.items` MUST NOT cover `@r0.catalog.items`!"
    );

    let fp_matching = DomainReadFootprint {
        function: "run_chunked_search".to_owned(),
        read_scopes,
        has_suspend_point: true,
        explicit_stable_clauses: vec!["catalog.items".to_owned()],
    };
    assert!(check_domain_stability(&fp_matching, &host_writes).is_ok());

    println!("[B3-C1] Producer mutations (1..7) + scoped stability checks REJECTED/VERIFIED!");
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn b3_real_zui_consumer_and_protocol_source_mutations() {
    let tmp = prepare_patched_zui_dir("zil_b3_mut_consumer_proto");

    const APPLY_OWNER: &str = "event_loop.AppController::apply_search_update";
    const APPLY_ENSURES_1: &str = "spec_clause::event_loop.apply_search_update::ensures_0";
    const APPLY_ENSURES_2: &str = "spec_clause::event_loop.apply_search_update::ensures_1";
    const APPLY_ENSURES_3: &str = "spec_clause::event_loop.apply_search_update::ensures_2";
    const APPLY_ENSURES_4: &str = "spec_clause::event_loop.apply_search_update::ensures_3";

    // 8. Consumer `apply_search_update` swallows all chunks (`return true`) in `event_loop.zil`
    //    Violates clause 0 (`result == old(self.is_gen_active(gen))`).
    run_zui_source_mutation_exact(
        &tmp,
        "consumer_swallows_chunks",
        "event_loop.zil",
        &[ExpectedFailureRule {
            owner: APPLY_OWNER,
            clause: APPLY_ENSURES_1,
            phase: "L3-smt",
            kind: FailureKind::Counterexample,
        }],
        |s| {
            s.replace(
                "        if self.closing || gen != self.query_gen {",
                "        return true;\n        if self.closing || gen != self.query_gen {",
            )
        },
    );
    // 9. Consumer `apply_search_update` pushes wrong item `self.matches.push(0)` in `event_loop.zil`
    //    Violates ONLY clause 1 (`self.matches.seq() == ...`), NEVER clause 2 (`self.searching`).
    let rep_corrupt_push = run_zui_source_mutation(
        &tmp,
        "consumer_corrupt_push",
        "event_loop.zil",
        &["L3-smt"],
        &[APPLY_ENSURES_2],
        &[FailureKind::CandidateCounterexample],
        |s| s.replace("self.matches.push(id);", "self.matches.push(0);"),
    );
    assert_exact_failure(
        "consumer_corrupt_push_owner",
        &rep_corrupt_push,
        &[ExpectedFailureRule {
            owner: APPLY_OWNER,
            clause: APPLY_ENSURES_2,
            phase: "L3-smt",
            kind: FailureKind::CandidateCounterexample,
        }],
    );
    // 10. Consumer `apply_search_update` omits `if done { self.searching = false; }` in `event_loop.zil`
    //     Violates ONLY clause 2 (`self.searching == ...`), NEVER clause 1 (`self.matches.seq()`).
    let rep_no_clear_searching = run_zui_source_mutation(
        &tmp,
        "consumer_no_clear_searching",
        "event_loop.zil",
        &["L3-smt"],
        &[APPLY_ENSURES_3],
        &[FailureKind::CandidateCounterexample],
        |s| {
            s.replace(
                "        if done {\n            self.searching = false;\n        }",
                "",
            )
        },
    );
    assert_exact_failure(
        "consumer_no_clear_searching_owner",
        &rep_no_clear_searching,
        &[ExpectedFailureRule {
            owner: APPLY_OWNER,
            clause: APPLY_ENSURES_3,
            phase: "L3-smt",
            kind: FailureKind::CandidateCounterexample,
        }],
    );
    // Cross-clause exclusivity control: swapping `consumer_corrupt_push` (`ensures_1`) and
    // `consumer_no_clear_searching` (`ensures_2`) MUST NOT cross-match each other's clause ID.
    assert!(
        !rep_corrupt_push
            .proved
            .as_ref()
            .unwrap()
            .trust_ledger
            .obligations
            .iter()
            .any(|o| o.name == APPLY_ENSURES_3 && o.status == ObligationStatus::Failed),
        "consumer_corrupt_push must NOT fail APPLY_ENSURES_3 ({APPLY_ENSURES_3})"
    );
    assert!(
        !rep_no_clear_searching
            .proved
            .as_ref()
            .unwrap()
            .trust_ledger
            .obligations
            .iter()
            .any(|o| o.name == APPLY_ENSURES_2 && o.status == ObligationStatus::Failed),
        "consumer_no_clear_searching must NOT fail APPLY_ENSURES_2 ({APPLY_ENSURES_2})"
    );
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert_exact_failure(
                "b3_corrupt_checked_as_clear",
                &rep_corrupt_push,
                &[ExpectedFailureRule {
                    owner: APPLY_OWNER,
                    clause: APPLY_ENSURES_3,
                    phase: "L3-smt",
                    kind: FailureKind::Counterexample,
                }],
            );
        }))
        .is_err(),
        "consumer_corrupt_push (`ensures_1`) MUST NOT be accepted as `ensures_2`!"
    );
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert_exact_failure(
                "b3_clear_checked_as_corrupt",
                &rep_no_clear_searching,
                &[ExpectedFailureRule {
                    owner: APPLY_OWNER,
                    clause: APPLY_ENSURES_2,
                    phase: "L3-smt",
                    kind: FailureKind::Counterexample,
                }],
            );
        }))
        .is_err(),
        "consumer_no_clear_searching (`ensures_2`) MUST NOT be accepted as `ensures_1`!"
    );

    // 11. Consumer `apply_search_update` omits `self.stale_discarded += 1;` on rejection!
    //     Violates clause 4 (`self.stale_discarded == ...`).
    run_zui_source_mutation_exact(
        &tmp,
        "consumer_no_stale_counter",
        "event_loop.zil",
        &[ExpectedFailureRule {
            owner: APPLY_OWNER,
            clause: APPLY_ENSURES_4,
            phase: "L3-smt",
            kind: FailureKind::Counterexample,
        }],
        |s| s.replace("            self.stale_discarded += 1;\n", ""),
    );
    // 12. Protocol observer mutation: `assert g == gen` -> `assert false` in `search.zilp`
    //     Triggers BOTH protocol-audit VacuousPremise AND async-protocol `after_on_chunk::assert_0` Counterexample.
    let rep_proto_assert_false = run_zui_source_mutation_exact(
        &tmp,
        "protocol_assert_false",
        "search.zilp",
        &[ExpectedFailureRule {
            owner: "OrderedChunks",
            clause: "protocol::OrderedChunks",
            phase: "protocol-audit",
            kind: FailureKind::VacuousPremise,
        }],
        |s| s.replace("assert g == gen", "assert false"),
    );
    assert_exact_failure(
        "protocol_assert_false_async",
        &rep_proto_assert_false,
        &[ExpectedFailureRule {
            owner: "search.run_chunked_search",
            clause: "spec_clause::search.run_chunked_search::protocol::OrderedChunks::after_on_chunk::assert_0",
            phase: "async-protocol",
            kind: FailureKind::Counterexample,
        }],
    );
    // 13. Consumer flips `gen != self.query_gen` -> `gen == self.query_gen`
    //     Violates clause 1 (`result == old(self.is_gen_active(gen))`).
    run_zui_source_mutation_exact(
        &tmp,
        "consumer_gen_eq_flip",
        "event_loop.zil",
        &[ExpectedFailureRule {
            owner: APPLY_OWNER,
            clause: APPLY_ENSURES_1,
            phase: "L3-smt",
            kind: FailureKind::Counterexample,
        }],
        |s| s.replace("gen != self.query_gen", "gen == self.query_gen"),
    );
    // 14. Consumer duplicates every item (`self.matches.push(id);` twice)
    //     Violates clause 2 (`self.matches.seq() == ...`).
    run_zui_source_mutation_exact(
        &tmp,
        "consumer_double_push",
        "event_loop.zil",
        &[ExpectedFailureRule {
            owner: APPLY_OWNER,
            clause: APPLY_ENSURES_2,
            phase: "L3-smt",
            kind: FailureKind::CandidateCounterexample,
        }],
        |s| {
            s.replace(
                "self.matches.push(id);",
                "self.matches.push(id);\n            self.matches.push(id);",
            )
        },
    );
    // 15. Consumer contract clause 1 mutated to `ensures false`
    run_zui_source_mutation_exact(
        &tmp,
        "consumer_ensures_false",
        "event_loop.zilp",
        &[ExpectedFailureRule {
            owner: APPLY_OWNER,
            clause: APPLY_ENSURES_1,
            phase: "L3-smt",
            kind: FailureKind::Counterexample,
        }],
        |s| {
            s.replace(
                "ensures result == old(self.is_gen_active(gen))",
                "ensures false",
            )
        },
    );
    // 16. Protocol `ensures success == finished` mutated to `ensures false`
    //     Triggers BOTH protocol-audit VacuousPremise AND async-protocol `OrderedChunks::ensures_1` Counterexample.
    let rep_proto_ensures_false = run_zui_source_mutation_exact(
        &tmp,
        "protocol_ensures_false",
        "search.zilp",
        &[ExpectedFailureRule {
            owner: "OrderedChunks",
            clause: "protocol::OrderedChunks",
            phase: "protocol-audit",
            kind: FailureKind::VacuousPremise,
        }],
        |s| s.replace("ensures success == finished", "ensures false"),
    );
    assert_exact_failure(
        "protocol_ensures_false_async",
        &rep_proto_ensures_false,
        &[ExpectedFailureRule {
            owner: "search.run_chunked_search",
            clause: "spec_clause::search.run_chunked_search::protocol::OrderedChunks::ensures_1",
            phase: "async-protocol",
            kind: FailureKind::Counterexample,
        }],
    );
    // 17. Protocol `delivered = delivered ++ xs` mutated to `delivered = delivered`
    //     Violates `OrderedChunks::loop_preservation_delivered` (and `ensures_2`).
    run_zui_source_mutation_exact(
        &tmp,
        "protocol_delivered_noop",
        "search.zilp",
        &[ExpectedFailureRule {
            owner: "search.run_chunked_search",
            clause: "spec_clause::search.run_chunked_search::protocol::OrderedChunks::loop_preservation_delivered",
            phase: "async-protocol",
            kind: FailureKind::CandidateCounterexample,
        }],
        |s| s.replace("delivered = delivered ++ xs", "delivered = delivered"),
    );
    // 18. Protocol has contradictory `assert g == gen` AND `assert g != gen`
    //     Triggers BOTH protocol-audit VacuousPremise AND async-protocol `after_on_chunk::assert_1` Counterexample.
    let rep_proto_contra = run_zui_source_mutation_exact(
        &tmp,
        "protocol_contradictory_asserts",
        "search.zilp",
        &[ExpectedFailureRule {
            owner: "OrderedChunks",
            clause: "protocol::OrderedChunks",
            phase: "protocol-audit",
            kind: FailureKind::VacuousPremise,
        }],
        |s| {
            s.replace(
                "assert g == gen",
                "assert g == gen\n        assert g != gen",
            )
        },
    );
    assert_exact_failure(
        "protocol_contradictory_asserts_async",
        &rep_proto_contra,
        &[ExpectedFailureRule {
            owner: "search.run_chunked_search",
            clause: "spec_clause::search.run_chunked_search::protocol::OrderedChunks::after_on_chunk::assert_1",
            phase: "async-protocol",
            kind: FailureKind::Counterexample,
        }],
    );

    println!(
        "[B3-C2] ALL 11 consumer & protocol real .zil/.zilp source mutations (8..18) REJECTED with exact (owner, clause, phase, kind, sat) binding!"
    );
    let _ = fs::remove_dir_all(&tmp);
}

// ============================================================================
// B4: Path-Sensitive `trust` + `#ghost linear` + `Drop`/`defer` & Sound FFI
// ============================================================================

#[test]
fn b4_trust_ghost_linear_drop_and_ffi_has_nul() {
    let mut opts = ProveCliOptions::default();
    opts.prove = ProveOptions {
        level: VerificationLevel::Smt,
        solver: SmtSolver::Cvc5,
        strict: true,
        ..ProveOptions::default()
    };

    // Valid `File` + explicit external C ABI assumption `#spec c_open_stub` (disclosed in TrustLedger.axioms)
    // + `open_c_path` wrapper proved from `c_open_stub` under L3 `--strict` semantic Alethe.
    let valid_src = r#"
#ghost linear struct FdPerm {
    fd: i32,
}

extern "C" fn c_open_stub(p: i64) -> i32;

#spec c_open_stub {
    requires has_nul(p)
    ensures result >= -1
}

pub struct File {
    pub fd: i32,
    ghost perm: FdPerm,
}

impl File {
    pub fn close(self, flag: bool) -> i32 {
        if flag {
            #ghost consume self.perm
        } else {
            #ghost consume self.perm
        }
        return self.fd;
    }
}

pub fn open_c_path(buf: i64, len: i64) -> i32 {
    trust {
        return c_open_stub(buf);
    }
}

#spec open_c_path {
    requires has_nul(buf) && raw_buf_valid(buf, len) && len > 0
    ensures result >= -1
}

pub fn main() -> i64 {
    let f = File { fd: 3i32, ghost perm: 0 };
    let _ = f.close(true);
    return 0;
}
"#;
    let rep_ok = prove_source("b4_valid", valid_src, None, &opts);
    let ok_mod = rep_ok
        .proved
        .as_ref()
        .unwrap_or_else(|| panic!("b4 valid proved: diags={:?}", rep_ok.diagnostics));
    assert_eq!(
        rep_ok.verdict(),
        Some(ProveVerdict::ProvedWithAssumptions),
        "B4 valid mutually-exclusive both-branch consume + sound FFI must prove with disclosed FFI assumption under strict Alethe! failures={:?}, obligations={:?}",
        ok_mod.trust_ledger.failures,
        ok_mod.trust_ledger.obligations
    );
    assert!(
        ok_mod
            .trust_ledger
            .axioms
            .iter()
            .any(|a| a.name.contains("c_open_stub")),
        "external FFI assumption for c_open_stub MUST be transparently disclosed in TrustLedger.axioms"
    );

    // Mutation 1: Single-branch consume (missing else) -> REJECTED.
    let single_branch = valid_src.replace(
        "        } else {\n            #ghost consume self.perm\n        }",
        "        }",
    );
    assert_exact_failure(
        "b4_single_branch",
        &prove_source("b4_single_branch", &single_branch, None, &opts),
        &[ExpectedFailureRule {
            owner: "File::close",
            clause: "drop_linear::File::close",
            phase: "unsafe-drop",
            kind: FailureKind::ContractViolation,
        }],
    );

    // Mutation 2: Early return before consume -> REJECTED.
    let early_ret = valid_src.replace(
        "        if flag {\n            #ghost consume self.perm\n        } else {\n            #ghost consume self.perm\n        }",
        "        if flag {\n            return -1i32;\n        }\n        #ghost consume self.perm",
    );
    assert_exact_failure(
        "b4_early_ret",
        &prove_source("b4_early_ret", &early_ret, None, &opts),
        &[ExpectedFailureRule {
            owner: "File::close",
            clause: "drop_linear::File::close",
            phase: "unsafe-drop",
            kind: FailureKind::ContractViolation,
        }],
    );

    // Mutation 3: Double-consume -> REJECTED.
    let double_close = valid_src.replace(
        "        if flag {\n            #ghost consume self.perm\n        } else {\n            #ghost consume self.perm\n        }",
        "        #ghost consume self.perm\n        #ghost consume self.perm",
    );
    assert_exact_failure(
        "b4_double_close",
        &prove_source("b4_double_close", &double_close, None, &opts),
        &[ExpectedFailureRule {
            owner: "File::close",
            clause: "drop_linear::File::close",
            phase: "unsafe-drop",
            kind: FailureKind::ContractViolation,
        }],
    );

    // Mutation 4: Unconditional leak -> REJECTED.
    let leak_src = valid_src.replace("#ghost consume self.perm", "");
    assert_exact_failure(
        "b4_leak",
        &prove_source("b4_leak", &leak_src, None, &opts),
        &[ExpectedFailureRule {
            owner: "File::close",
            clause: "drop_linear::File::close",
            phase: "unsafe-drop",
            kind: FailureKind::ContractViolation,
        }],
    );

    // Mutation 5: Missing `has_nul(buf)` precondition -> REJECTED.
    let missing_nul = valid_src.replace("has_nul(buf) && ", "");
    assert_exact_failure(
        "b4_missing_nul",
        &prove_source("b4_missing_nul", &missing_nul, None, &opts),
        &[ExpectedFailureRule {
            owner: "open_c_path",
            clause: "ffi_nul::open_c_path",
            phase: "unsafe-ffi",
            kind: FailureKind::ContractViolation,
        }],
    );

    // Mutation 6: FFI wrapper claiming `ensures false` -> REJECTED.
    let ensures_false = valid_src.replace(
        "#spec open_c_path {\n    requires has_nul(buf) && raw_buf_valid(buf, len) && len > 0\n    ensures result >= -1\n}",
        "#spec open_c_path {\n    requires has_nul(buf) && raw_buf_valid(buf, len) && len > 0\n    ensures false\n}",
    );
    assert_exact_failure(
        "b4_ensures_false",
        &prove_source("b4_ensures_false", &ensures_false, None, &opts),
        &[ExpectedFailureRule {
            owner: "open_c_path",
            clause: "spec_clause::open_c_path::ensures_0",
            phase: "unsafe-ffi",
            kind: FailureKind::Counterexample,
        }],
    );

    // Mutation 7: FFI wrapper with NO `#spec` -> Incomplete (never clean, zero solver crashes).
    let no_ffi_spec = valid_src.replace(
        "#spec open_c_path {\n    requires has_nul(buf) && raw_buf_valid(buf, len) && len > 0\n    ensures result >= -1\n}",
        "",
    );
    let rep_unspec = prove_source("b4_no_ffi_spec", &no_ffi_spec, None, &opts);
    let unspec_mod = rep_unspec.proved.as_ref().expect("unspec module");
    assert_eq!(
        rep_unspec.verdict(),
        Some(ProveVerdict::Incomplete),
        "unannotated FFI function MUST produce Incomplete verdict (NEVER clean!)"
    );
    assert!(!unspec_mod.trust_ledger.has_tool_or_infra_failure());
    assert!(!rep_unspec.is_proved());
    assert!(!unspec_mod.trust_ledger.is_clean());
    assert!(unspec_mod.metrics.unproved_obligations >= 1);

    // Mutation 8: Inconsistent `extern "C"` assumption (`ensures false`) -> REJECTED.
    let bad_extern_spec = valid_src.replace(
        "#spec c_open_stub {\n    requires has_nul(p)\n    ensures result >= -1\n}",
        "#spec c_open_stub {\n    requires has_nul(p)\n    ensures false\n}",
    );
    assert_exact_failure(
        "b4_bad_extern_spec",
        &prove_source("b4_bad_extern_spec", &bad_extern_spec, None, &opts),
        &[ExpectedFailureRule {
            owner: "c_open_stub",
            clause: "ffi_assumption::c_open_stub",
            phase: "unsafe-ffi",
            kind: FailureKind::VacuousPremise,
        }],
    );

    // Bonus: `defer { #ghost consume self.perm }` settles across early return cleanly.
    let defer_valid = valid_src.replace(
        "        if flag {\n            #ghost consume self.perm\n        } else {\n            #ghost consume self.perm\n        }",
        "        defer {\n            #ghost consume self.perm\n        }\n        if flag {\n            return -1i32;\n        }",
    );
    let rep_defer = prove_source("b4_defer_valid", &defer_valid, None, &opts);
    assert_eq!(
        rep_defer.verdict(),
        Some(ProveVerdict::ProvedWithAssumptions),
        "defer linear ghost consume across early return must pass (with disclosed FFI assumption): {:?}",
        rep_defer.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );

    println!(
        "[B4] PROVED valid mutually-exclusive branch + defer + sound FFI; ALL 8 adversarial mutations REJECTED!"
    );
}

// ============================================================================
// B6: Zero-Impact Normal Compilation — Bit-for-Bit Identical LLVM IR & Object
// ============================================================================

#[test]
fn b6_zero_impact_bit_for_bit_identical_llvm_ir_and_object_bytes() {
    let dir_plain = unique_temp_dir("zil_b6_plain");
    let dir_formal = unique_temp_dir("zil_b6_formal");

    let plain_src = r#"
pub struct Counter {
    pub value: i64,
}

pub fn add_checked(a: i64, b: i64) -> i64 {
    return a +% b;
}

pub fn main() -> i64 {
    let c = Counter { value: 10 };
    return add_checked(c.value, 32);
}
"#;

    let formal_src = r#"
#ghost linear struct CounterToken {
    id: i64,
}

#model fn spec_sum(x: i64, y: i64) -> i64 {
    x + y
}

#lemma sum_comm(x: i64, y: i64) {
    ensures spec_sum(x, y) == spec_sum(y, x)
    #proof { smt }
}

#protocol CounterProto(v: i64) {
    var seen = 0
    after[phase=all] add_checked(a, b) -> r {
        assert a >= 0
        seen = r
    }
    ensures seen >= 0
}

pub struct Counter {
    pub value: i64,
    ghost tok: CounterToken,
}

#inv Counter {
    self.value >= 0
}

pub fn add_checked(a: i64, b: i64, ghost witness: Proof<a >= 0 && b >= 0>) -> i64 {
    #assert a >= 0
    #proof { smt }
    return a +% b;
}

#spec add_checked {
    requires a >= 0 && b >= 0
    ensures result == a + b
}

pub fn main() -> i64 {
    let c = Counter { value: 10, ghost tok: 0 };
    return add_checked(c.value, 32, ghost 0);
}
"#;

    // Deliberately broken `.zilp` sidecar next to `formal` proves normal `zil build` never reads `.zilp`.
    let broken_sidecar = "#axiom forbidden_in_sidecar { ensures false }\nUNPARSEABLE @@@ GARBAGE\n";

    let plain_file = dir_plain.join("prog.zil");
    let formal_file = dir_formal.join("prog.zil");
    fs::write(&plain_file, plain_src).expect("write plain");
    fs::write(&formal_file, formal_src).expect("write formal");
    fs::write(dir_formal.join("prog.zilp"), broken_sidecar).expect("write broken sidecar");

    let emit_plain = dir_plain.join("emit");
    let emit_formal = dir_formal.join("emit");
    fs::create_dir_all(&emit_plain).expect("mkdir emit plain");
    fs::create_dir_all(&emit_formal).expect("mkdir emit formal");

    let bin_plain = exe_path(&dir_plain, "prog_bin");
    let bin_formal = exe_path(&dir_formal, "prog_bin");

    let mut opts_plain = CompileOptions::default();
    opts_plain.backend = NativeBackend::Clang;
    opts_plain.stop_after = Stage::Build;
    opts_plain.emit_dir = Some(emit_plain.clone());
    opts_plain.output = Some(bin_plain.clone());

    let mut opts_formal = CompileOptions::default();
    opts_formal.backend = NativeBackend::Clang;
    opts_formal.stop_after = Stage::Build;
    opts_formal.emit_dir = Some(emit_formal.clone());
    opts_formal.output = Some(bin_formal.clone());

    let rep_plain = compile_path(&plain_file, &opts_plain);
    let rep_formal = compile_path(&formal_file, &opts_formal);
    assert_eq!(
        rep_plain.status,
        ResultCategory::Success,
        "plain build failed: {:?}",
        rep_plain.diagnostics
    );
    assert_eq!(
        rep_formal.status,
        ResultCategory::Success,
        "formal build failed (must ignore .zilp and erase all formal/ghost items): {:?}",
        rep_formal.diagnostics
    );

    let ll_plain_path = rep_plain.artifacts.get("llvm").expect("plain .ll artifact");
    let ll_formal_path = rep_formal
        .artifacts
        .get("llvm")
        .expect("formal .ll artifact");
    let ll_plain = fs::read_to_string(ll_plain_path).expect("read plain .ll");
    let ll_formal = fs::read_to_string(ll_formal_path).expect("read formal .ll");
    let norm_plain = ll_plain.replace(&dir_plain.display().to_string(), "<DIR>");
    let norm_formal = ll_formal.replace(&dir_formal.display().to_string(), "<DIR>");
    assert_eq!(
        norm_plain, norm_formal,
        "LLVM IR (.ll) with vs without formal annotations + ghost params/fields + .zilp MUST be bit-for-bit identical!"
    );

    let obj_plain = dir_plain.join("prog.o");
    let obj_formal = dir_formal.join("prog.o");
    let clang = clang_bin();
    assert!(
        Command::new(&clang)
            .args(["-O2", "-c", "-x", "ir"])
            .arg(ll_plain_path)
            .arg("-o")
            .arg(&obj_plain)
            .status()
            .expect("clang plain .o")
            .success()
    );
    assert!(
        Command::new(&clang)
            .args(["-O2", "-c", "-x", "ir"])
            .arg(ll_formal_path)
            .arg("-o")
            .arg(&obj_formal)
            .status()
            .expect("clang formal .o")
            .success()
    );
    let bytes_plain = fs::read(&obj_plain).expect("read plain .o");
    let bytes_formal = fs::read(&obj_formal).expect("read formal .o");
    assert_eq!(
        bytes_plain, bytes_formal,
        "Compiled native .o object bytes MUST be 100% bit-for-bit identical!"
    );

    assert_eq!(
        Command::new(&bin_plain).status().expect("run plain").code(),
        Some(42)
    );
    assert_eq!(
        Command::new(&bin_formal)
            .status()
            .expect("run formal")
            .code(),
        Some(42)
    );

    println!(
        "[B6] PASS: bit-for-bit identical LLVM IR ({} bytes) AND native -O2 .o ({} bytes) with vs without formal specs/ghosts/.zilp!",
        norm_plain.len(),
        bytes_plain.len()
    );

    let _ = fs::remove_dir_all(&dir_plain);
    let _ = fs::remove_dir_all(&dir_formal);
}

// ============================================================================
// B7: Independent Generic Async Protocol (`PagedStream`) — Zero Adapter LOC
// ============================================================================

const PAGED_STREAM_ZIL: &str = r#"
pub struct Record {
    pub seq_no: i64,
    pub payload: i64,
}

pub struct StreamSource {
    pub records: Vec<Record>,
}

pub struct StreamStats {
    pub loads_started: i64,
    pub loads_cancelled: i64,
    pub loads_completed: i64,
}

pub struct PageSink {
    pub active_stream: u64,
    pub shutting_down: bool,
    pub loading: bool,
    pub stale_dropped: i64,
    pub collected: Vec<i64>,
}

impl PageSink {
    pub fn is_stream_open(self^, sid: u64) -> bool with sync {
        return !self.shutting_down && self.active_stream == sid;
    }

    pub fn accept_page(
        self~,
        sid: u64,
        page: Vec<i64>,
        eof: bool,
    ) -> bool {
        if self.shutting_down || sid != self.active_stream {
            self.stale_dropped += 1;
            return false;
        }
        var k: i64 = 0;
        while k < page.len() {
            let val: i64 = page.at(k).*;
            self.collected.push(val);
            k += 1;
        }
        if eof {
            self.loading = false;
        }
        return true;
    }
}

pub fn load_all_pages<@w, @a>(
    stream_id: u64,
    src: StreamSource@a,
    is_stream_open: (dyn Fn^(u64) -> bool)@w,
    emit_page: (dyn Fn^(u64, Vec<i64>, bool) -> bool)@w,
    stats: StreamStats@w,
    page_size: i64,
) -> bool {
    stats.loads_started += 1;
    var stopped: bool = false;
    defer {
        if stopped || is_cancelled() {
            stats.loads_cancelled += 1;
        }
        stats.loads_completed += 1;
    }

    let count = src.records.len();
    let stride = if page_size > 0 { page_size } else { 64 };
    var pos: i64 = 0;

    if count == 0 {
        var empty_page: Vec<i64> = Vec.new();
        if !emit_page(stream_id, empty_page, true) {
            stopped = true;
            return false;
        }
        return true;
    }

    while pos < count {
        if is_cancelled() || !is_stream_open(stream_id) {
            stopped = true;
            return false;
        }

        let limit = if pos + stride < count { pos + stride } else { count };
        var page: Vec<i64> = Vec.new();
        var j = pos;
        while j < limit {
            let rec = src.records.at(j);
            page.push(rec.seq_no);
            j += 1;
        }

        if is_cancelled() || !is_stream_open(stream_id) {
            stopped = true;
            return false;
        }

        let is_eof = limit == count;
        if !emit_page(stream_id, page, is_eof) {
            stopped = true;
            return false;
        }

        pos = limit;
        if pos < count {
            yield_now();
        }
    }

    return true;
}

pub fn main() -> i64 {
    return 0;
}
"#;

const PAGED_STREAM_ZILP: &str = r#"
#model fn expected_seq_nos(rs: Seq<Record>) -> Seq<i64> {
    rs.map(r => r.seq_no)
}

#lemma expected_seq_nos_split(a: Seq<Record>, b: Seq<Record>) {
    ensures expected_seq_nos(a ++ b) == expected_seq_nos(a) ++ expected_seq_nos(b)
    #proof {
        induct a {
            base: { refl }
            step: { ih(tail) }
        }
    }
}

#protocol PagedStream(sid: u64, expected_pages: Seq<i64>, ok_done: bool, aborted: bool) {
    var received = Seq.empty()
    var closed = false
    var failed = false
    after[phase=all] emit_page(s, pg, eof) -> accepted {
        assert s == sid
        assert !closed && !failed
        if accepted {
            received = received ++ pg
            assert received.is_prefix_of(expected_pages)
            if eof {
                assert received == expected_pages
                closed = true
            }
        } else {
            failed = true
        }
    }
    ensures received.is_prefix_of(expected_pages)
    ensures ok_done == closed
    ensures ok_done ==> received == expected_pages
    ensures !ok_done ==> aborted
    ensures_cancel received.is_prefix_of(expected_pages) && !closed
}

#spec load_all_pages {
    stable src.records
    let want = old(expected_seq_nos(src.records.seq()))
    ensures emit_page satisfies PagedStream(
        sid: old(stream_id),
        expected_pages: want,
        ok_done: result,
        aborted: cancelled || inactive || rejected
    )
    ensures_cancel contribution(stats.loads_cancelled) == 1
}

#spec accept_page {
    ensures result == old(self.is_stream_open(sid))
    ensures self.collected.seq() == old(self.collected.seq()) ++ (if result { old(page.seq()) } else { [] })
    ensures self.loading == (old(self.loading) && !(result && eof))
    ensures self.stale_dropped == old(self.stale_dropped) + (if result { 0 } else { 1 })
    ensures self.active_stream == old(self.active_stream)
    ensures self.shutting_down == old(self.shutting_down)
}
"#;

#[test]
fn b7_reusable_async_paged_stream_zero_adapter_loc() {
    let mut strict_opts = ProveCliOptions::default();
    strict_opts.prove = ProveOptions {
        level: VerificationLevel::Smt,
        solver: SmtSolver::Cvc5,
        strict: true,
        require_empty_catalog_done: true,
        ..ProveOptions::default()
    };

    let rep = prove_source(
        "b7_paged_stream",
        PAGED_STREAM_ZIL,
        Some(PAGED_STREAM_ZILP),
        &strict_opts,
    );
    let proved = rep.proved.as_ref().unwrap_or_else(|| {
        panic!(
            "B7 PagedStream must pass Layer 1; diags={:?}",
            rep.diagnostics
        )
    });
    assert_eq!(
        rep.verdict(),
        Some(ProveVerdict::ProvedWithAssumptions),
        "B7 PagedStream MUST be PROVED (with disclosed open stable src.records) under full L3 --strict! failures={:?}, incomplete={:?}",
        proved.trust_ledger.failures,
        proved
            .trust_ledger
            .obligations
            .iter()
            .filter(|o| o.status.is_unproved_or_incomplete())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        proved.metrics.verifier_adapter_loc, None,
        "runtime ProveMetrics must leave verifier_adapter_loc unmeasured (verified by static audit)"
    );
    assert_eq!(proved.trust_ledger.smt_trusted_vcs.len(), 0);
    assert!(
        proved.trust_ledger.smt_checked_proofs.len() >= 13,
        "expected >= 13 semantic Alethe proof-checked VCs for PagedStream, got {}",
        proved.trust_ledger.smt_checked_proofs.len()
    );

    type PagedStreamMutation<'a> = (
        &'a str,
        bool,
        &'a str,
        &'a str,
        &'a [&'a str],
        &'a [&'a str],
        &'a [FailureKind],
    );
    let mutations: [PagedStreamMutation<'_>; 8] = [
        (
            "wrong_stream_id",
            false,
            "is_stream_open(stream_id)",
            "is_stream_open(stream_id + 1u64)",
            &["async-protocol"],
            &["spec_clause::load_all_pages::protocol::PagedStream::ensures_3"],
            &[FailureKind::CandidateCounterexample],
        ),
        (
            "missing_empty_eof",
            false,
            "    if count == 0 {\n        var empty_page: Vec<i64> = Vec.new();\n        if !emit_page(stream_id, empty_page, true) {\n            stopped = true;\n            return false;\n        }\n        return true;\n    }\n",
            "",
            &["async-protocol"],
            &["spec_clause::load_all_pages::protocol::PagedStream::ensures_1"],
            &[FailureKind::Counterexample],
        ),
        (
            "cancel_after_eof",
            false,
            "        if pos < count {\n            yield_now();",
            "        if count >= 0 {\n            yield_now();",
            &["async-protocol"],
            &["spec_clause::load_all_pages::protocol::PagedStream::ensures_cancel_0"],
            &[FailureKind::CandidateCounterexample],
        ),
        (
            "protocol_received_noop",
            true,
            "received = received ++ pg",
            "received = received",
            &["async-protocol"],
            &["spec_clause::load_all_pages::protocol::PagedStream::loop_preservation_received"],
            &[FailureKind::CandidateCounterexample],
        ),
        (
            "protocol_ensures_false",
            true,
            "ensures ok_done == closed",
            "ensures false",
            &["protocol-audit"],
            &["protocol::PagedStream"],
            &[FailureKind::VacuousPremise],
        ),
        (
            "sink_double_push",
            false,
            "self.collected.push(val);",
            "self.collected.push(val);\n            self.collected.push(val);",
            &["L3-smt"],
            &["spec_clause::accept_page::ensures_1"],
            &[FailureKind::Counterexample],
        ),
        (
            "sink_flip_sid_cmp",
            false,
            "sid != self.active_stream",
            "sid == self.active_stream",
            &["L3-smt"],
            &["spec_clause::accept_page::ensures_0"],
            &[FailureKind::Counterexample],
        ),
        (
            "sink_missing_stale_counter",
            false,
            "            self.stale_dropped += 1;\n",
            "",
            &["L3-smt"],
            &["spec_clause::accept_page::ensures_3"],
            &[FailureKind::Counterexample],
        ),
    ];
    let expected_owners: [&str; 8] = [
        "load_all_pages",
        "load_all_pages",
        "load_all_pages",
        "load_all_pages",
        "PagedStream",
        "PageSink::accept_page",
        "PageSink::accept_page",
        "PageSink::accept_page",
    ];

    let mut missing_empty_eof_report = None;
    for (idx, (label, mutate_zilp, from, to, phases, obligations, kinds)) in
        mutations.into_iter().enumerate()
    {
        let (zil, zilp) = if mutate_zilp {
            let m = PAGED_STREAM_ZILP.replacen(from, to, 1);
            assert_ne!(m, PAGED_STREAM_ZILP, "B7 mutation `{label}` must apply");
            (PAGED_STREAM_ZIL.to_owned(), m)
        } else {
            let m = PAGED_STREAM_ZIL.replacen(from, to, 1);
            assert_ne!(m, PAGED_STREAM_ZIL, "B7 mutation `{label}` must apply");
            (m, PAGED_STREAM_ZILP.to_owned())
        };
        let mrep = prove_source(&format!("b7_mut_{label}"), &zil, Some(&zilp), &strict_opts);
        assert_genuine_rejection(label, &mrep, phases, obligations, kinds);
        assert_exact_failure(
            label,
            &mrep,
            &[ExpectedFailureRule {
                owner: expected_owners[idx],
                clause: obligations[0],
                phase: phases[0],
                kind: kinds[0],
            }],
        );
        if label == "protocol_ensures_false" {
            assert_exact_failure(
                "protocol_ensures_false_async",
                &mrep,
                &[ExpectedFailureRule {
                    owner: "load_all_pages",
                    clause: "spec_clause::load_all_pages::protocol::PagedStream::ensures_1",
                    phase: "async-protocol",
                    kind: FailureKind::Counterexample,
                }],
            );
        }
        if label == "missing_empty_eof" {
            missing_empty_eof_report = Some(mrep);
        }
    }

    // Same-protocol cross-clause negative control for B7 (`PagedStream::ensures_1` vs `ensures_3`):
    // keeping the implementation intact and flipping `ensures !ok_done ==> aborted` (`ensures_3`)
    // MUST fail ONLY on `ensures_3`, MUST be disjoint from `missing_empty_eof` (`ensures_1`), and
    // MUST BE REJECTED when checked against `missing_empty_eof`'s target (and vice versa).
    const PAGED_ENSURES_1: &str = "spec_clause::load_all_pages::protocol::PagedStream::ensures_1";
    const PAGED_ENSURES_3: &str = "spec_clause::load_all_pages::protocol::PagedStream::ensures_3";
    let missing_eof_rep = missing_empty_eof_report.expect("missing_empty_eof report");
    let wrong_abort_zilp = PAGED_STREAM_ZILP.replacen(
        "ensures !ok_done ==> aborted",
        "ensures !ok_done ==> !aborted",
        1,
    );
    assert_ne!(wrong_abort_zilp, PAGED_STREAM_ZILP);
    let wrong_abort_rep = prove_source(
        "b7_intact_body_wrong_abort",
        PAGED_STREAM_ZIL,
        Some(&wrong_abort_zilp),
        &strict_opts,
    );
    assert_exact_failure(
        "b7_intact_body_wrong_abort_on_ensures_3",
        &wrong_abort_rep,
        &[ExpectedFailureRule {
            owner: "load_all_pages",
            clause: PAGED_ENSURES_3,
            phase: "async-protocol",
            kind: FailureKind::CandidateCounterexample,
        }],
    );
    let eof_clauses: BTreeSet<_> = missing_eof_rep
        .proved
        .as_ref()
        .unwrap()
        .trust_ledger
        .failures
        .iter()
        .map(|f| f.clause.clone())
        .collect();
    let abort_clauses: BTreeSet<_> = wrong_abort_rep
        .proved
        .as_ref()
        .unwrap()
        .trust_ledger
        .failures
        .iter()
        .map(|f| f.clause.clone())
        .collect();
    assert!(
        eof_clauses.is_disjoint(&abort_clauses),
        "missing_empty_eof ({eof_clauses:?}) and wrong_abort ({abort_clauses:?}) must have disjoint failure clauses"
    );
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert_genuine_rejection(
                "b7_wrong_abort_checked_as_missing_empty_eof",
                &wrong_abort_rep,
                &["async-protocol"],
                &[PAGED_ENSURES_1],
                &[FailureKind::Counterexample],
            );
        }))
        .is_err(),
        "PagedStream `ensures_3` failure MUST NOT be accepted as `missing_empty_eof` (`ensures_1`)!"
    );
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert_exact_failure(
                "b7_missing_empty_eof_checked_as_ensures_3",
                &missing_eof_rep,
                &[ExpectedFailureRule {
                    owner: "load_all_pages",
                    clause: PAGED_ENSURES_3,
                    phase: "async-protocol",
                    kind: FailureKind::Counterexample,
                }],
            );
        }))
        .is_err(),
        "PagedStream `ensures_1` failure MUST NOT be accepted as `ensures_3`!"
    );
    // Broad/coarse wildcard patterns MUST be rejected by `assert_genuine_rejection` itself.
    for coarse in [
        "::return_ensures",
        "spec_clause::load_all_pages::",
        "load_all_pages",
    ] {
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                assert_genuine_rejection(
                    "b7_reject_coarse_matcher",
                    &missing_eof_rep,
                    &["async-protocol"],
                    &[coarse],
                    &[FailureKind::Counterexample],
                );
            }))
            .is_err(),
            "coarse matcher `{coarse}` MUST be rejected!"
        );
    }

    println!(
        "[B7] Reusable async `PagedStream` PROVED (L3 --strict semantic Alethe, alethe_checked={}) + ALL 8 real source mutations REJECTED with exact (owner, clause, phase, kind, sat) binding + cross-clause negative controls!",
        proved.trust_ledger.smt_checked_proofs.len()
    );
}

// ============================================================================
// B8: Three Structurally Distinct Protocols Verified With Zero Adapter LOC
//   - B8a: Counting protocol (`CountPages`: 0 params, 1 Int ghost, 1 handler)
//   - B8b: Request-Response protocol (`RequestResponse`: 2 params, 3 Int ghosts, 2 handlers)
//   - B8c: Resource Lifecycle protocol (`OpenUseClose`: 0 params, 2 Int ghosts, 3 handlers + loop)
// ============================================================================

#[test]
fn b8_three_structurally_distinct_protocols_zero_adapter_loc() {
    let mut strict_opts = ProveCliOptions::default();
    strict_opts.prove = ProveOptions {
        level: VerificationLevel::Smt,
        solver: SmtSolver::Cvc5,
        strict: true,
        require_empty_catalog_done: true,
        ..ProveOptions::default()
    };

    // --- B8a: Counting protocol (`CountPages`) ---
    let count_zil = r#"
pub struct Item { pub id: i64, }

pub fn emit_all<@w>(
    xs: Vec<Item>,
    emit_page: (dyn Fn^(Vec<i64>) -> bool)@w,
) -> bool {
    var pos: i64 = 0;
    let n = xs.len();
    if n == 0 {
        var empty: Vec<i64> = Vec.new();
        if !emit_page(empty) { return false; }
        return true;
    }
    while pos < n {
        var pg: Vec<i64> = Vec.new();
        let it = xs.at(pos);
        pg.push(it.id);
        if !emit_page(pg) { return false; }
        pos += 1;
    }
    return true;
}

pub fn main() -> i64 { return 0; }
"#;
    let count_zilp = r#"
#protocol CountPages() {
    var count = 0
    after[phase=all] emit_page(pg) -> accepted {
        count = count + 1
    }
    ensures count >= 1
}

#spec emit_all {
    ensures emit_page satisfies CountPages()
}
"#;
    let rep_a = prove_source("b8a_count_pages", count_zil, Some(count_zilp), &strict_opts);
    let proved_a = rep_a
        .proved
        .as_ref()
        .unwrap_or_else(|| panic!("B8a must pass Layer 1: {:?}", rep_a.diagnostics));
    assert_eq!(
        rep_a.verdict(),
        Some(ProveVerdict::Proved),
        "B8a CountPages MUST PROVE under --strict Alethe! failures={:?}",
        proved_a.trust_ledger.failures
    );
    let count_mut = count_zil.replacen(
        "    if n == 0 {\n        var empty: Vec<i64> = Vec.new();\n        if !emit_page(empty) { return false; }\n        return true;\n    }\n",
        "",
        1,
    );
    assert_ne!(count_mut, count_zil);
    let rep_a_mut = prove_source("b8a_count_mut", &count_mut, Some(count_zilp), &strict_opts);
    assert_exact_failure(
        "b8a_count_mut",
        &rep_a_mut,
        &[ExpectedFailureRule {
            owner: "emit_all",
            clause: "spec_clause::emit_all::protocol::CountPages::ensures_0",
            phase: "async-protocol",
            kind: FailureKind::Counterexample,
        }],
    );

    // --- B8b: Request-Response protocol (`RequestResponse`: 2 distinct handlers) ---
    let rpc_zil = r#"
pub fn dispatch_rpc<@w>(
    req_id: u64,
    send_req: (dyn Fn^(u64) -> bool)@w,
    send_resp: (dyn Fn^(u64, i64) -> bool)@w,
) -> bool {
    if !send_req(req_id) {
        return false;
    }
    if !send_resp(req_id, 200) {
        return false;
    }
    return true;
}

pub fn main() -> i64 { return 0; }
"#;
    let rpc_zilp = r#"
#protocol RequestResponse(expected_id: u64, replied: bool) {
    var reqs = 0
    var resps = 0
    var last_req_id = 0
    after[phase=all] send_req(id) -> accepted {
        assert reqs == 0 && resps == 0
        assert id == expected_id
        if accepted {
            reqs = reqs + 1
            last_req_id = id
        }
    }
    after[phase=all] send_resp(id, code) -> accepted {
        assert reqs == 1 && resps == 0
        assert id == last_req_id
        if accepted {
            resps = resps + 1
        }
    }
    ensures resps <= reqs
    ensures resps <= 1
    ensures replied == (resps == 1)
}

#spec dispatch_rpc {
    ensures send_req satisfies RequestResponse(
        expected_id: old(req_id),
        replied: result
    )
}
"#;
    let rep_b = prove_source("b8b_req_resp", rpc_zil, Some(rpc_zilp), &strict_opts);
    let proved_b = rep_b
        .proved
        .as_ref()
        .unwrap_or_else(|| panic!("B8b must pass Layer 1: {:?}", rep_b.diagnostics));
    assert_eq!(
        rep_b.verdict(),
        Some(ProveVerdict::Proved),
        "B8b RequestResponse MUST PROVE under --strict Alethe! failures={:?}",
        proved_b.trust_ledger.failures
    );
    const RPC_ENSURES_0: &str = "spec_clause::dispatch_rpc::protocol::RequestResponse::ensures_0";
    const RPC_ENSURES_2: &str = "spec_clause::dispatch_rpc::protocol::RequestResponse::ensures_2";
    const RPC_AFTER_RESP_0: &str =
        "spec_clause::dispatch_rpc::protocol::RequestResponse::after_send_resp::assert_0";
    const RPC_AFTER_RESP_1: &str =
        "spec_clause::dispatch_rpc::protocol::RequestResponse::after_send_resp::assert_1";

    let rpc_mutations: [(&str, &str, &str, ExpectedFailureRule); 4] = [
        (
            "double_response",
            "    return true;",
            "    let _ = send_resp(req_id, 200);\n    return true;",
            ExpectedFailureRule {
                owner: "dispatch_rpc",
                clause: RPC_AFTER_RESP_0,
                phase: "async-protocol",
                kind: FailureKind::Counterexample,
            },
        ),
        (
            "wrong_resp_id",
            "send_resp(req_id, 200)",
            "send_resp(req_id + 1u64, 200)",
            ExpectedFailureRule {
                owner: "dispatch_rpc",
                clause: RPC_AFTER_RESP_1,
                phase: "async-protocol",
                kind: FailureKind::Counterexample,
            },
        ),
        (
            "missing_response_returns_true",
            "    if !send_resp(req_id, 200) {\n        return false;\n    }\n",
            "",
            ExpectedFailureRule {
                owner: "dispatch_rpc",
                clause: RPC_ENSURES_2,
                phase: "async-protocol",
                kind: FailureKind::Counterexample,
            },
        ),
        (
            "resp_before_req",
            "    if !send_req(req_id) {",
            "    let _ = send_resp(req_id, 200);\n    if !send_req(req_id) {",
            ExpectedFailureRule {
                owner: "dispatch_rpc",
                clause: RPC_AFTER_RESP_0,
                phase: "async-protocol",
                kind: FailureKind::Counterexample,
            },
        ),
    ];
    for (label, from, to, rule) in rpc_mutations {
        let m = rpc_zil.replacen(from, to, 1);
        assert_ne!(m, rpc_zil, "B8b mutation `{label}` must apply");
        let mr = prove_source(
            &format!("b8b_mut_{label}"),
            &m,
            Some(rpc_zilp),
            &strict_opts,
        );
        assert_exact_failure(label, &mr, &[rule]);
    }
    // Negative control: mutating `ensures resps <= reqs` (`ensures_0`) to `ensures resps < reqs`
    // on the clean implementation MUST fail ONLY on `ensures_0`, and MUST BE REJECTED when checked
    // against `missing_response_returns_true`'s target (`ensures_2`: `replied == (resps == 1)`).
    let rpc_diff_zilp = rpc_zilp.replacen("ensures resps <= reqs", "ensures resps < reqs", 1);
    assert_ne!(rpc_diff_zilp, rpc_zilp);
    let rep_b_diff = prove_source(
        "b8b_diff_clause",
        rpc_zil,
        Some(&rpc_diff_zilp),
        &strict_opts,
    );
    assert_exact_failure(
        "b8b_diff_clause_on_ensures_0",
        &rep_b_diff,
        &[ExpectedFailureRule {
            owner: "dispatch_rpc",
            clause: RPC_ENSURES_0,
            phase: "async-protocol",
            kind: FailureKind::Counterexample,
        }],
    );
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert_exact_failure(
                "b8b_diff_clause_checked_as_ensures_2",
                &rep_b_diff,
                &[ExpectedFailureRule {
                    owner: "dispatch_rpc",
                    clause: RPC_ENSURES_2,
                    phase: "async-protocol",
                    kind: FailureKind::Counterexample,
                }],
            );
        }))
        .is_err(),
        "protocol failure on `ensures_0` MUST NOT be accepted as `ensures_2`!"
    );

    // --- B8c: Resource Lifecycle protocol (`OpenUseClose`: 3 distinct handlers + loop) ---
    let res_zil = r#"
pub fn run_lifecycle<@w>(
    n: i64,
    open_res: (dyn Fn^() -> bool)@w,
    use_res: (dyn Fn^() -> bool)@w,
    close_res: (dyn Fn^() -> bool)@w,
) -> bool {
    if !open_res() {
        return false;
    }
    var i: i64 = 0;
    while i < n {
        let _ = use_res();
        i += 1;
    }
    let _ = close_res();
    return true;
}

pub fn main() -> i64 { return 0; }
"#;
    let res_zilp = r#"
#protocol OpenUseClose() {
    var state = 0
    var uses = 0
    after[phase=all] open_res() -> ok {
        assert state == 0
        if ok {
            state = 1
        }
    }
    after[phase=all] use_res() -> ok {
        assert state == 1
        uses = uses + 1
    }
    after[phase=all] close_res() -> ok {
        assert state == 1
        state = 2
    }
    ensures state == 0 || state == 2
}

#spec run_lifecycle {
    ensures open_res satisfies OpenUseClose()
}
"#;
    let rep_c = prove_source("b8c_open_use_close", res_zil, Some(res_zilp), &strict_opts);
    let proved_c = rep_c
        .proved
        .as_ref()
        .unwrap_or_else(|| panic!("B8c must pass Layer 1: {:?}", rep_c.diagnostics));
    assert_eq!(
        rep_c.verdict(),
        Some(ProveVerdict::Proved),
        "B8c OpenUseClose MUST PROVE under --strict Alethe! failures={:?}",
        proved_c.trust_ledger.failures
    );
    let res_mutations: [(&str, &str, &str, ExpectedFailureRule); 4] = [
        (
            "use_before_open",
            "    if !open_res() {",
            "    let _ = use_res();\n    if !open_res() {",
            ExpectedFailureRule {
                owner: "run_lifecycle",
                clause: "spec_clause::run_lifecycle::protocol::OpenUseClose::after_use_res::assert_0",
                phase: "async-protocol",
                kind: FailureKind::Counterexample,
            },
        ),
        (
            "missing_close",
            "    let _ = close_res();\n",
            "",
            ExpectedFailureRule {
                owner: "run_lifecycle",
                clause: "spec_clause::run_lifecycle::protocol::OpenUseClose::ensures_0",
                phase: "async-protocol",
                kind: FailureKind::Counterexample,
            },
        ),
        (
            "double_close",
            "    let _ = close_res();",
            "    let _ = close_res();\n    let _ = close_res();",
            ExpectedFailureRule {
                owner: "run_lifecycle",
                clause: "spec_clause::run_lifecycle::protocol::OpenUseClose::after_close_res::assert_0",
                phase: "async-protocol",
                kind: FailureKind::Counterexample,
            },
        ),
        (
            "use_after_close",
            "    let _ = close_res();",
            "    let _ = close_res();\n    let _ = use_res();",
            ExpectedFailureRule {
                owner: "run_lifecycle",
                clause: "spec_clause::run_lifecycle::protocol::OpenUseClose::after_use_res::assert_0",
                phase: "async-protocol",
                kind: FailureKind::Counterexample,
            },
        ),
    ];
    for (label, from, to, rule) in res_mutations {
        let m = res_zil.replacen(from, to, 1);
        assert_ne!(m, res_zil, "B8c mutation `{label}` must apply");
        let mr = prove_source(
            &format!("b8c_mut_{label}"),
            &m,
            Some(res_zilp),
            &strict_opts,
        );
        assert_exact_failure(label, &mr, &[rule]);
    }

    println!(
        "[B8] 3 structurally distinct protocols PROVED under --strict Alethe: CountPages ({} VCs), RequestResponse ({} VCs), OpenUseClose ({} VCs) + ALL 9 mutations REJECTED with exact (owner, clause, phase, kind, sat) binding!",
        proved_a.trust_ledger.smt_checked_proofs.len(),
        proved_b.trust_ledger.smt_checked_proofs.len(),
        proved_c.trust_ledger.smt_checked_proofs.len(),
    );
}

#[test]
fn static_audit_zil_prove_contains_zero_benchmark_specific_adapters() {
    fn collect_rs_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                collect_rs_files(&p, out);
            } else if p.extension().is_some_and(|e| e == "rs") {
                out.push(p);
            }
        }
    }

    let prove_src = repo_root().join("crates/zil-prove/src");
    let mut files = Vec::new();
    collect_rs_files(&prove_src, &mut files);
    assert!(
        !files.is_empty(),
        "expected Rust source files under {}",
        prove_src.display()
    );

    // None of the benchmark or application-specific symbols from B1..B8 / ZUI
    // may appear in `crates/zil-prove/src/` non-test production code.
    let forbidden_tokens = [
        "zui_search",
        "search_worker",
        "PagedStream",
        "CountPages",
        "RequestResponse",
        "OpenUseClose",
        "emit_page",
        "apply_search_result",
        "b3_zui",
    ];
    let mut violations = Vec::new();
    for path in &files {
        let text = std::fs::read_to_string(path).expect("read zil-prove source");
        // Exclude inline `#[cfg(test)]` modules at the bottom of source files.
        let prod_code = text.split("#[cfg(test)]").next().unwrap_or(&text);
        for (idx, line) in prod_code.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with("//") {
                continue;
            }
            for tok in forbidden_tokens {
                if line.contains(tok) {
                    violations.push(format!("{}:{}: `{tok}`", path.display(), idx + 1));
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "static adapter audit failed: found benchmark-specific symbols in crates/zil-prove/src: {violations:?}"
    );
}
