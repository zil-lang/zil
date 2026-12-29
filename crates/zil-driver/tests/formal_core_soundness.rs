#![cfg(feature = "formal")]

//! Comprehensive Layer-2 formal soundness integration tests:
//! - Symbol namespace isolation (`field-last` in both param orders, `quant-generated`)
//! - Versioned heap across suspension points (all 7 `suspend-*` shapes + loop suspension)
//! - Loop candidate elimination (2nd-iteration falsification, `stop` havoc, Vec copy layouts)
//! - Multi-module per-module grouped proving (colliding names `a.read` / `b.read`, orphan rejection)
//! - Shared Layer-1 `VerifiedProgram` reuse (`prove_verified`) and `.zilp` isolation on ordinary `check`/`build`
//! - Proof kernel K1–K8 soundness and anti-vacuity checks

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use zil_base::ResultCategory;
use zil_driver::{
    CompilationSession, CompileOptions, FailureKind, FrontendResult, ObligationStatus,
    ProveCliOptions, ProveOptions, ProveVerdict, SmtSolver, Stage, compile_path, prove_path,
    prove_source, prove_verified,
};

#[derive(Clone, Copy, Debug)]
struct ExpectedFailureRule<'a> {
    owner: &'a str,
    clause: &'a str,
    phase: &'a str,
    kind: FailureKind,
}

fn assert_exact_failure(
    label: &str,
    rep: &zil_driver::ProveReport,
    expected_rules: &[ExpectedFailureRule<'_>],
) {
    assert!(
        !expected_rules.is_empty(),
        "case `{label}` must specify at least one ExpectedFailureRule"
    );
    for rule in expected_rules {
        assert!(
            !rule.owner.is_empty(),
            "case `{label}` rule must specify a non-empty exact owner"
        );
        assert!(
            rule.clause.contains("::")
                && !rule.clause.starts_with("::")
                && !rule.clause.ends_with("::"),
            "case `{label}` clause `{}` MUST be an exact full clause ID",
            rule.clause
        );
    }
    let proved = rep.proved.as_ref().unwrap_or_else(|| {
        panic!(
            "case `{label}` must compile through Layer 1 so Layer 2 rejects the semantic property; diags={:?}",
            rep.diagnostics
        )
    });
    assert_eq!(
        rep.verdict(),
        Some(ProveVerdict::Failed),
        "case `{label}` must reach ProveVerdict::Failed (got {:?}); failures={:?}, obligations={:?}",
        rep.verdict(),
        proved.trust_ledger.failures,
        proved.trust_ledger.obligations
    );
    assert!(
        !proved.trust_ledger.obligations.is_empty(),
        "case `{label}` produced 0 obligations; cannot count as a genuine rejection"
    );
    let expects_solver_error = expected_rules
        .iter()
        .any(|rule| rule.kind == FailureKind::SolverError);
    if !expects_solver_error {
        assert!(
            !proved.trust_ledger.has_tool_or_infra_failure(),
            "case `{label}` encountered solver/tool failure: failures={:?}",
            proved.trust_ledger.failures
        );
    }
    let matched = proved.trust_ledger.failures.iter().any(|f| {
        expected_rules.iter().any(|rule| {
            let owner_ok = f.owner.as_deref() == Some(rule.owner);
            let clause_ok = f.clause.as_deref() == Some(rule.clause);
            let phase_ok = f.phase == rule.phase;
            let kind_ok = f.kind == rule.kind;
            let ce_ok = f.kind != FailureKind::Counterexample
                || f.counterexample
                    .as_deref()
                    .is_some_and(|ce| ce.trim_start().starts_with("sat"));
            owner_ok && clause_ok && phase_ok && kind_ok && ce_ok
        })
    });
    assert!(
        matched,
        "case `{label}` did NOT fail on any expected exact (owner, clause, phase, kind, sat) rule on a single FailureRecord! expected={expected_rules:?}; actual={:?}",
        proved.trust_ledger.failures
    );
}

fn unique_temp_dir(label: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "zil_formal_core_{label}_{}_{}",
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn opts_z3() -> ProveCliOptions {
    let mut o = ProveCliOptions::default();
    o.prove.solver = SmtSolver::Z3;
    o.prove.strict = false;
    o
}

fn opts_cvc5_strict() -> ProveCliOptions {
    let mut o = ProveCliOptions::default();
    o.prove.solver = SmtSolver::Cvc5;
    o.prove.strict = true;
    o
}

#[test]
fn symbol_namespace_isolates_field_projection_and_quantifier_binders() {
    // 1a. `field-last`: parameter `cell_value` vs field `cell.value` (original param order).
    let src_last = r#"
pub struct Counter { pub value: i64, }
pub fn extract<@w>(cell_value: i64, cell: Counter) -> i64 {
    return cell.value;
}
pub fn main() -> i64 { return 0; }
"#;
    let bad_spec = "#spec extract { ensures result == cell_value }";
    let good_spec = "#spec extract { ensures result == cell.value }";

    for opts in [opts_z3(), opts_cvc5_strict()] {
        let rep = prove_source("field_last", src_last, Some(bad_spec), &opts);
        assert_exact_failure(
            "field_last",
            &rep,
            &[ExpectedFailureRule {
                owner: "extract",
                clause: "spec_clause::extract::ensures_0",
                phase: "L3-smt",
                kind: FailureKind::Counterexample,
            }],
        );

        let rep_ok = prove_source("field_last_valid", src_last, Some(good_spec), &opts);
        assert_eq!(
            rep_ok.verdict(),
            Some(ProveVerdict::Proved),
            "field-last-valid must prove on {:?} (strict={})",
            opts.prove.solver,
            opts.prove.strict
        );
    }

    // 1b. Swapped parameter order `(cell, cell_value)` must also reject false equality.
    let src_swapped = r#"
pub struct Counter { pub value: i64, }
pub fn extract<@w>(cell: Counter, cell_value: i64) -> i64 {
    return cell.value;
}
pub fn main() -> i64 { return 0; }
"#;
    for opts in [opts_z3(), opts_cvc5_strict()] {
        let rep = prove_source("field_swapped", src_swapped, Some(bad_spec), &opts);
        assert_exact_failure(
            "field_swapped",
            &rep,
            &[ExpectedFailureRule {
                owner: "extract",
                clause: "spec_clause::extract::ensures_0",
                phase: "L3-smt",
                kind: FailureKind::Counterexample,
            }],
        );
    }

    // 2. `quant-generated`: parameter literally named `__qvar_0_k` must not collide with
    //    generated quantifier binder in `forall k: i64, result == k`.
    let src_quant = r#"
pub fn ident<@w>(__qvar_0_k: i64) -> i64 { return __qvar_0_k; }
pub fn main() -> i64 { return 0; }
"#;
    let spec_quant = "#spec ident { ensures forall k: i64, result == k }";
    for opts in [opts_z3(), opts_cvc5_strict()] {
        let rep = prove_source("quant_generated", src_quant, Some(spec_quant), &opts);
        assert_exact_failure(
            "quant_generated",
            &rep,
            &[ExpectedFailureRule {
                owner: "ident",
                clause: "spec_clause::ident::ensures_0",
                phase: "L3-smt",
                kind: FailureKind::Counterexample,
            }],
        );
    }
}

#[test]
fn suspend_heap_versions_cover_all_seven_interference_shapes_and_loops() {
    let src_direct = r#"
pub struct @Catalog { pub value: i64, }
pub fn scan<@w>(catalog: Catalog@w) -> i64 {
    let saved = catalog.value;
    yield_now();
    return saved;
}
pub fn revise<@w>(cat: Catalog@w) -> i64 {
    cat.value = 5;
    return 5;
}
pub fn main() -> i64 { return 0; }
"#;
    let src_implicit = r#"
pub struct @Catalog { pub value: i64, }
pub fn scan<@w>(catalog: Catalog@w) -> i64 {
    yield_now();
    return 0;
}
pub fn revise<@w>(cat: Catalog@w) -> i64 {
    cat.value = 5;
    return 5;
}
pub fn main() -> i64 { return 0; }
"#;
    let src_post = r#"
pub struct @Catalog { pub value: i64, }
pub fn scan<@w>(catalog: Catalog@w) -> i64 {
    yield_now();
    let saved = catalog.value;
    return saved;
}
pub fn revise<@w>(cat: Catalog@w) -> i64 {
    cat.value = 5;
    return 5;
}
pub fn main() -> i64 { return 0; }
"#;

    let cases: [(&str, &str, &str, ProveVerdict, bool); 7] = [
        (
            "suspend_direct",
            src_direct,
            "#spec scan { ensures result == catalog.value }",
            ProveVerdict::Failed,
            false,
        ),
        (
            "suspend_direct_stable",
            src_direct,
            "#spec scan { stable catalog.value\n ensures result == catalog.value }",
            ProveVerdict::ProvedWithAssumptions,
            true,
        ),
        (
            "suspend_implicit",
            src_implicit,
            "#spec scan { ensures catalog.value == old(catalog.value) }",
            ProveVerdict::Failed,
            false,
        ),
        (
            "suspend_implicit_stable",
            src_implicit,
            "#spec scan { stable catalog.value\n ensures catalog.value == old(catalog.value) }",
            ProveVerdict::ProvedWithAssumptions,
            true,
        ),
        (
            "suspend_post",
            src_post,
            "#spec scan { ensures result == old(catalog.value) }",
            ProveVerdict::Failed,
            false,
        ),
        (
            "suspend_post_stable",
            src_post,
            "#spec scan { stable catalog.value\n ensures result == old(catalog.value) }",
            ProveVerdict::ProvedWithAssumptions,
            true,
        ),
        (
            "suspend_valid",
            src_post,
            "#spec scan { ensures result == catalog.value }",
            ProveVerdict::Proved,
            false,
        ),
    ];

    for opts in [opts_z3(), opts_cvc5_strict()] {
        for (name, src, sidecar, expected, expect_stability_ledger) in cases {
            let rep = prove_source(name, src, Some(sidecar), &opts);
            if expected == ProveVerdict::Failed {
                assert_exact_failure(
                    name,
                    &rep,
                    &[ExpectedFailureRule {
                        owner: "scan",
                        clause: "spec_clause::scan::ensures_0",
                        phase: "L3-smt",
                        kind: FailureKind::Counterexample,
                    }],
                );
            } else {
                assert_eq!(
                    rep.verdict(),
                    Some(expected),
                    "case `{name}` failed on {:?} (strict={}): {:?}",
                    opts.prove.solver,
                    opts.prove.strict,
                    rep.proved.as_ref().map(|p| &p.trust_ledger.failures)
                );
            }
            let ledger = &rep.proved.as_ref().expect("proved module").trust_ledger;
            assert_eq!(
                !ledger.stability_assumptions.is_empty(),
                expect_stability_ledger,
                "case `{name}` stability_assumptions mismatch"
            );
            if expect_stability_ledger {
                assert!(
                    ledger
                        .stability_assumptions
                        .iter()
                        .any(|s| s.function == "scan" && s.scope == "catalog.value")
                );
            }
        }
    }

    // Suspension inside a loop must also havoc non-stable domain fields at the loop header.
    let src_loop_yield = r#"
pub struct @Catalog { pub value: i64, }
pub fn scan_loop<@w>(catalog: Catalog@w, n: i64) -> i64 {
    var i: i64 = 0;
    var last: i64 = catalog.value;
    while i < n {
        last = catalog.value;
        yield_now();
        i = i + 1;
    }
    return last;
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_no_stable = prove_source(
        "loop_yield_unstable",
        src_loop_yield,
        Some("#spec scan_loop { requires n > 0\n ensures result == old(catalog.value) }"),
        &opts_cvc5_strict(),
    );
    assert_exact_failure(
        "loop_yield_unstable",
        &rep_no_stable,
        &[ExpectedFailureRule {
            owner: "scan_loop",
            clause: "spec_clause::scan_loop::ensures_0",
            phase: "L3-smt",
            kind: FailureKind::Counterexample,
        }],
    );

    let rep_stable = prove_source(
        "loop_yield_stable",
        src_loop_yield,
        Some(
            "#spec scan_loop { requires n > 0\n stable catalog.value\n ensures result == old(catalog.value) }",
        ),
        &opts_cvc5_strict(),
    );
    assert_eq!(
        rep_stable.verdict(),
        Some(ProveVerdict::ProvedWithAssumptions)
    );
}

#[test]
fn loop_candidate_elimination_stop_havoc_and_vec_copy_layouts() {
    // 1. 2nd-iteration falsification: `pending=0; cell.value=pending; pending=1` must retract
    //    `pending == 0`, re-verify `cell.value == 0`, retract it too, and fail the postcondition.
    let src_second_iter_bug = r#"
pub struct Counter { pub value: i64, }
pub fn mutate<@w>(cell: Counter~, n: i64) -> i64 {
    var i: i64 = 0;
    var pending: i64 = 0;
    while i < n {
        cell.value = pending;
        pending = 1;
        i = i + 1;
    }
    return cell.value;
}
pub fn main() -> i64 { return 0; }
"#;
    let spec_zero = "#spec mutate { requires n > 0\n ensures result == 0 }";
    for opts in [opts_z3(), opts_cvc5_strict()] {
        let rep = prove_source(
            "loop_second_iter_bug",
            src_second_iter_bug,
            Some(spec_zero),
            &opts,
        );
        assert_exact_failure(
            "loop_second_iter_bug",
            &rep,
            &[ExpectedFailureRule {
                owner: "mutate",
                clause: "spec_clause::mutate::ensures_0",
                phase: "L3-smt",
                kind: FailureKind::Counterexample,
            }],
        );
    }

    // Positive control: `pending = 0` kept idempotent across iterations proves cleanly.
    let src_second_iter_ok = r#"
pub struct Counter { pub value: i64, }
pub fn mutate<@w>(cell: Counter~, n: i64) -> i64 {
    var i: i64 = 0;
    var pending: i64 = 0;
    while i < n {
        cell.value = pending;
        pending = 0;
        i = i + 1;
    }
    return cell.value;
}
pub fn main() -> i64 { return 0; }
"#;
    for opts in [opts_z3(), opts_cvc5_strict()] {
        let rep = prove_source(
            "loop_second_iter_ok",
            src_second_iter_ok,
            Some(spec_zero),
            &opts,
        );
        assert_eq!(rep.verdict(), Some(ProveVerdict::Proved));
    }

    // 2. `stop` havoc: mutating loop bound from 1 to 2 must refute `#assert i < 1`.
    let src_stop_havoc = r#"
pub fn grow_stop<@w>() -> i64 {
    var i: i64 = 0;
    var stop: i64 = 1;
    while i < stop {
        #assert i < 1
        stop = 2;
        i = i + 1;
    }
    return i;
}
pub fn main() -> i64 { return 0; }
"#;
    for opts in [opts_z3(), opts_cvc5_strict()] {
        let rep = prove_source("loop_stop_havoc", src_stop_havoc, None, &opts);
        assert_exact_failure(
            "loop_stop_havoc",
            &rep,
            &[ExpectedFailureRule {
                owner: "grow_stop",
                clause: "stmt::grow_stop::assert_0",
                phase: "inline-stmt",
                kind: FailureKind::Counterexample,
            }],
        );
    }

    // 3. Pure Vec-copy loop in header-len, before-loop-len, and body-indexed layouts.
    let src_copy_in_header = r#"
pub struct BoxVec { pub dst: Vec<i64>, }
pub fn copy_all(out: BoxVec~, src: Vec<i64>^) -> i64 {
    var i: i64 = 0;
    while i < src.len() {
        let elem = src[i];
        out.dst.push(elem);
        i = i + 1;
    }
    return out.dst.len();
}
pub fn main() -> i64 { return 0; }
"#;
    let src_copy_before_loop = r#"
pub struct BoxVec { pub dst: Vec<i64>, }
pub fn copy_all(out: BoxVec~, src: Vec<i64>^) -> i64 {
    var i: i64 = 0;
    let total = src.len();
    while i < total {
        let elem = src[i];
        out.dst.push(elem);
        i = i + 1;
    }
    return out.dst.len();
}
pub fn main() -> i64 { return 0; }
"#;
    let src_copy_in_body = r#"
pub struct BoxVec { pub dst: Vec<i64>, }
pub fn copy_all(out: BoxVec~, src: Vec<i64>^) -> i64 {
    var i: i64 = 0;
    while i < src.len() {
        let idx = i;
        out.dst.push(src[idx]);
        i = i + 1;
    }
    return out.dst.len();
}
pub fn main() -> i64 { return 0; }
"#;
    let copy_spec = "#spec copy_all { ensures out.dst == old(out.dst) ++ src }";
    for (name, src) in [
        ("copy_in_header", src_copy_in_header),
        ("copy_before_loop", src_copy_before_loop),
        ("copy_in_body", src_copy_in_body),
    ] {
        let rep = prove_source(name, src, Some(copy_spec), &opts_cvc5_strict());
        assert_eq!(
            rep.verdict(),
            Some(ProveVerdict::Proved),
            "vec copy layout `{name}` failed: diags={:?} failures={:?}",
            rep.diagnostics,
            rep.proved.as_ref().map(|p| &p.trust_ledger.failures)
        );
    }
}

#[test]
fn multi_module_grouped_proving_isolates_colliding_names_and_rejects_orphans() {
    let dir = unique_temp_dir("multimod");
    fs::write(dir.join("a.zil"), "pub fn read() -> i64 { return 1; }\n").unwrap();
    fs::write(dir.join("a.zilp"), "#spec read { ensures result == 1 }\n").unwrap();
    fs::write(dir.join("b.zil"), "pub fn read() -> i64 { return 2; }\n").unwrap();
    fs::write(dir.join("b.zilp"), "#spec read { ensures result == 999 }\n").unwrap();
    let entry = dir.join("main.zil");
    fs::write(
        &entry,
        r#"
import a;
import b;
pub fn main() -> i64 {
    return a.read() + b.read();
}
"#,
    )
    .unwrap();

    let rep = prove_path(&entry, &opts_cvc5_strict());
    assert_exact_failure(
        "multimod_b_read",
        &rep,
        &[ExpectedFailureRule {
            owner: "b.read",
            clause: "spec_clause::b.read::ensures_0",
            phase: "L3-smt",
            kind: FailureKind::Counterexample,
        }],
    );
    let proved = rep.proved.expect("proved report");
    let ob_a = proved
        .trust_ledger
        .obligations
        .iter()
        .find(|o| o.name == "spec_clause::a.read::ensures_0")
        .expect("a.read obligation present");
    let ob_b = proved
        .trust_ledger
        .obligations
        .iter()
        .find(|o| o.name == "spec_clause::b.read::ensures_0")
        .expect("b.read obligation present");
    assert_eq!(ob_a.status, ObligationStatus::ProvedAlethe);
    assert_eq!(ob_b.status, ObligationStatus::Failed);
    assert_eq!(rep.sidecar_files.len(), 2);

    // Orphan rule: attaching a `#spec` in `a.zilp` for a function not declared in `a.zil` fails.
    fs::write(
        dir.join("a.zilp"),
        "#spec nonexistent_foreign_fn { ensures result == 1 }\n",
    )
    .unwrap();
    let orphan_rep = prove_path(&entry, &opts_z3());
    assert_eq!(orphan_rep.status, ResultCategory::SafeReject);
    assert!(
        orphan_rep
            .diagnostics
            .iter()
            .any(|d| d.code == "E-PROVE-SIDECAR"),
        "expected E-PROVE-SIDECAR, got: {:?}",
        orphan_rep.diagnostics
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn prove_verified_reuses_layer1_and_ordinary_check_build_ignore_zilp_sidecars() {
    let dir = unique_temp_dir("shared_layer1");
    let entry = dir.join("main.zil");
    let sidecar = dir.join("main.zilp");
    fs::write(
        &entry,
        r#"
pub fn add_one(x: i64) -> i64 {
    return x + 1;
}
pub fn main() -> i64 {
    return add_one(41);
}
"#,
    )
    .unwrap();
    fs::write(
        &sidecar,
        "#spec add_one { requires x >= 0 && x < 1000\n ensures result == x + 1 }\n",
    )
    .unwrap();

    // 1. Prepare VerifiedProgram ONCE with retain_sources=true and feed straight into prove_verified.
    let compile_opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let mut session = CompilationSession::new();
    let (program, report) = match session.prepare_verified_path(&entry, &compile_opts, true) {
        FrontendResult::Ready { program, report } => (program, report),
        FrontendResult::Stopped(r) => panic!("expected Ready, got {:?}", r.diagnostics),
    };
    assert_eq!(report.verification_runs, 1);

    let prove_opts = ProveOptions {
        solver: SmtSolver::Cvc5,
        strict: true,
        ..ProveOptions::default()
    };
    let rep = prove_verified("main", &program, None, &prove_opts);
    assert_eq!(rep.verdict(), Some(ProveVerdict::Proved));

    // 2. Ordinary `compile_path` check must be completely unaffected by editing or corrupting `.zilp`!
    let check_before = compile_path(&entry, &compile_opts);
    assert_eq!(check_before.status, ResultCategory::Success);
    assert_eq!(check_before.verification_runs, 1);

    fs::write(&sidecar, "THIS IS NOT VALID ZILP SYNTAX {{{ #spec ???").unwrap();
    let check_after = compile_path(&entry, &compile_opts);
    assert_eq!(check_after.status, ResultCategory::Success);
    assert_eq!(check_after.verification_runs, 1);
    assert_eq!(
        check_before.input_fingerprint,
        check_after.input_fingerprint
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn kernel_soundness_axiom_disclosure_and_vacuous_requires_fail_closed() {
    // 1. Vacuous `#spec` preconditions (`x > 10 && x < 0`) must NEVER prove `result == 999`.
    let src_vac = r#"
pub fn f(x: i64) -> i64 { return x; }
pub fn main() -> i64 { return 0; }
"#;
    let rep_vac = prove_source(
        "vacuous_spec",
        src_vac,
        Some("#spec f { requires x > 10 && x < 0\n ensures result == 999 }"),
        &opts_cvc5_strict(),
    );
    assert_exact_failure(
        "vacuous_spec",
        &rep_vac,
        &[ExpectedFailureRule {
            owner: "f",
            clause: "spec_clause::f::ensures_0",
            phase: "L3-smt",
            kind: FailureKind::VacuousPremise,
        }],
    );

    // 2. Inline `#axiom` is always disclosed in TrustLedger.axioms (never hidden),
    //    while `#axiom` inside a `.zilp` sidecar is rejected.
    let src_ax = r#"
#axiom("external hardware invariant") fn trust_env() { true }
pub fn id(x: i64) -> i64 { return x; }
#spec id { ensures result == x }
pub fn main() -> i64 { return 0; }
"#;
    let rep_ax = prove_source("axiom_disclosed", src_ax, None, &opts_cvc5_strict());
    assert_eq!(
        rep_ax.verdict(),
        Some(ProveVerdict::ProvedWithAssumptions),
        "axiom_disclosed relies on #axiom -> ProvedWithAssumptions: diags={:?} failures={:?}",
        rep_ax.diagnostics,
        rep_ax.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
    let ledger = &rep_ax.proved.as_ref().expect("proved").trust_ledger;
    assert_eq!(ledger.axioms.len(), 1);
    assert_eq!(ledger.axioms[0].name, "trust_env");

    let rep_sidecar_ax = prove_source(
        "sidecar_axiom_forbidden",
        "pub fn id(x: i64) -> i64 { return x; }\npub fn main() -> i64 { return 0; }\n",
        Some("#axiom(\"forbidden\") fn illegal_in_sidecar() { true }"),
        &opts_z3(),
    );
    assert_eq!(rep_sidecar_ax.status, ResultCategory::SafeReject);
}

#[test]
fn loop_header_call_condition_never_proves_vacuous_exit() {
    // Regression: `while flip(a)` must allocate fresh symbols on every header evaluation,
    // never reusing the pre-loop condition symbol to produce vacuous `v && !v`.
    let src = r#"
pub fn flip(a: i64) -> bool {
    return a > 0;
}
pub fn loop_with_call_cond(a0: i64) -> i64 {
    var a: i64 = a0;
    var x: i64 = 0;
    while flip(a) {
        x = 1;
        a = a - 1;
    }
    return x;
}
pub fn main() -> i64 { return 0; }
"#;
    let bad_spec = "#spec loop_with_call_cond { ensures result == 0 }";
    for opts in [opts_z3(), opts_cvc5_strict()] {
        let rep = prove_source("loop_call_cond_false", src, Some(bad_spec), &opts);
        assert_exact_failure(
            "loop_call_cond_false",
            &rep,
            &[ExpectedFailureRule {
                owner: "loop_with_call_cond",
                clause: "spec_clause::loop_with_call_cond::ensures_0",
                phase: "L3-smt",
                kind: FailureKind::CandidateCounterexample,
            }],
        );
    }
}

#[test]
fn lemma_smt_isolates_user_params_from_quantifier_binders() {
    // Regression: `#lemma bad(qv0: i64)` must NOT capture the internal `qv0` quantifier binder.
    let src = r#"
#lemma bad_qv0(qv0: i64) {
    ensures forall k: i64, qv0 == k
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep = prove_source("lemma_qv0_capture", src, None, &opts_z3());
    assert_exact_failure(
        "lemma_qv0_capture",
        &rep,
        &[ExpectedFailureRule {
            owner: "bad_qv0",
            clause: "lemma::bad_qv0",
            phase: "proof-kernel",
            kind: FailureKind::KernelViolation,
        }],
    );

    let src2 = r#"
#lemma bad_qvar(__qvar_0_k: i64) {
    ensures forall k: i64, __qvar_0_k == k
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep2 = prove_source("lemma_qvar_capture", src2, None, &opts_z3());
    assert_exact_failure(
        "lemma_qvar_capture",
        &rep2,
        &[ExpectedFailureRule {
            owner: "bad_qvar",
            clause: "lemma::bad_qvar",
            phase: "proof-kernel",
            kind: FailureKind::KernelViolation,
        }],
    );
}

#[test]
fn mutable_callee_writes_havoc_local_structs_scalars_and_scope_ptrs() {
    // 1. `&mut local_struct` passed to a callee in straight-line code AND inside a loop.
    let src_local_struct = r#"
pub struct Counter { pub value: i64, }
pub fn inc(c: Counter~) {
    c.value = c.value + 1;
}
pub fn straight_line() -> i64 {
    var s: Counter = Counter { value: 0 };
    inc(s~);
    return s.value;
}
pub fn in_loop(n: i64) -> i64 {
    var s: Counter = Counter { value: 0 };
    var i: i64 = 0;
    while i < n {
        inc(s~);
        i = i + 1;
    }
    return s.value;
}
pub fn main() -> i64 { return 0; }
"#;
    for opts in [opts_z3(), opts_cvc5_strict()] {
        let rep1 = prove_source(
            "local_struct_straight",
            src_local_struct,
            Some("#spec straight_line { ensures result == 0 }"),
            &opts,
        );
        assert_exact_failure(
            "local_struct_straight",
            &rep1,
            &[ExpectedFailureRule {
                owner: "straight_line",
                clause: "spec_clause::straight_line::ensures_0",
                phase: "L3-smt",
                kind: FailureKind::CandidateCounterexample,
            }],
        );
        let rep2 = prove_source(
            "local_struct_loop",
            src_local_struct,
            Some("#spec in_loop { requires n >= 0\n ensures result == 0 }"),
            &opts,
        );
        assert_exact_failure(
            "local_struct_loop",
            &rep2,
            &[ExpectedFailureRule {
                owner: "in_loop",
                clause: "spec_clause::in_loop::ensures_0",
                phase: "L3-smt",
                kind: FailureKind::CandidateCounterexample,
            }],
        );
    }

    // 2. Direct `ScopePtr` callee mutation and `ScopePtr` copy-alias mutation.
    let src_scope_ptr = r#"
pub struct @Catalog { pub value: i64, }
pub fn bump<@w>(c: Catalog@w) {
    c.value = c.value + 1;
}
pub fn via_alias<@w>(catalog: Catalog@w) -> i64 {
    let saved = catalog.value;
    let alias = catalog;
    bump(alias);
    return saved;
}
pub fn main() -> i64 { return 0; }
"#;
    for opts in [opts_z3(), opts_cvc5_strict()] {
        let rep = prove_source(
            "scope_ptr_alias_callee",
            src_scope_ptr,
            Some("#spec via_alias { ensures result == catalog.value }"),
            &opts,
        );
        assert_exact_failure(
            "scope_ptr_alias_callee",
            &rep,
            &[ExpectedFailureRule {
                owner: "via_alias",
                clause: "spec_clause::via_alias::ensures_0",
                phase: "L3-smt",
                kind: FailureKind::CandidateCounterexample,
            }],
        );
    }
}

#[test]
fn multi_region_stability_and_header_suspend_fail_closed() {
    // Unqualified `stable Catalog.value` must NOT stabilize a second region `@b` in multi-region fn.
    let src_multi_reg = r#"
pub struct @Catalog { pub value: i64, }
pub fn two_regions<@a, @b>(x: Catalog@a, y: Catalog@b) -> i64 {
    let saved = y.value;
    yield_now();
    return saved;
}
pub fn writer<@r>(c: Catalog@r) {
    c.value = 99;
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_multi = prove_source(
        "multi_region_unqualified_stable",
        src_multi_reg,
        Some("#spec two_regions { stable Catalog.value\n ensures result == y.value }"),
        &opts_z3(),
    );
    assert_exact_failure(
        "multi_region_unqualified_stable",
        &rep_multi,
        &[ExpectedFailureRule {
            owner: "two_regions",
            clause: "spec_clause::two_regions::ensures_0",
            phase: "L3-smt",
            kind: FailureKind::Counterexample,
        }],
    );

    // Loop header suspension must havoc non-stable domain fields.
    let src_hdr_susp = r#"
pub struct @Catalog { pub value: i64, }
pub fn poll_step<@w>(c: Catalog@w) -> bool {
    yield_now();
    return c.value > 0;
}
pub fn wait_loop<@w>(catalog: Catalog@w) -> i64 {
    let saved = catalog.value;
    while poll_step(catalog) {
        let _ = 0;
    }
    return saved;
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_hdr = prove_source(
        "loop_header_suspend",
        src_hdr_susp,
        Some("#spec wait_loop { ensures result == catalog.value }"),
        &opts_z3(),
    );
    assert_exact_failure(
        "loop_header_suspend",
        &rep_hdr,
        &[ExpectedFailureRule {
            owner: "wait_loop",
            clause: "spec_clause::wait_loop::ensures_0",
            phase: "L3-smt",
            kind: FailureKind::CandidateCounterexample,
        }],
    );
}

#[test]
fn vec_copy_loop_with_no_trap_checks_body_traps() {
    let src = r#"
pub struct BoxVec { pub dst: Vec<i64>, }
pub fn copy_div(out: BoxVec~, src: Vec<i64>^, d: i64) -> i64 {
    var i: i64 = 0;
    while i < src.len() {
        let q = 10 / d;
        let elem = src[i];
        out.dst.push(elem);
        let _ = q;
        i = i + 1;
    }
    return 0;
}
pub fn main() -> i64 { return 0; }
"#;
    let rep = prove_source(
        "vec_copy_no_trap_div",
        src,
        Some("#spec copy_div { no_trap }"),
        &opts_z3(),
    );
    assert_exact_failure(
        "vec_copy_no_trap_div",
        &rep,
        &[ExpectedFailureRule {
            owner: "copy_div",
            clause: "no_trap::copy_div::bb3_i1_Div",
            phase: "no-trap-arith",
            kind: FailureKind::Counterexample,
        }],
    );
}

#[test]
fn multi_module_rejects_duplicate_protocols_and_cross_module_sidecars() {
    let dir = unique_temp_dir("multi_mod_collisions");
    fs::write(
        dir.join("a.zil"),
        r#"
#protocol Shared(x: i64) {
    ensures x == x
}
pub fn read() -> i64 { return 1; }
"#,
    )
    .unwrap();
    fs::write(
        dir.join("b.zil"),
        r#"
#protocol Shared(x: i64) {
    ensures x == x
}
pub fn read() -> i64 { return 2; }
"#,
    )
    .unwrap();
    let entry = dir.join("main.zil");
    fs::write(
        &entry,
        r#"
import a;
import b;
pub fn main() -> i64 { return a.read() + b.read(); }
"#,
    )
    .unwrap();

    let rep = prove_path(&entry, &opts_z3());
    assert_exact_failure(
        "duplicate_protocol_shared",
        &rep,
        &[ExpectedFailureRule {
            owner: "main",
            clause: "spec_collision::main::0",
            phase: "spec-lower",
            kind: FailureKind::SpecOrInputError,
        }],
    );

    // Now test cross-module sidecar bypass (`a.zilp` trying to specify `#spec b.read`).
    fs::write(dir.join("a.zil"), "pub fn read() -> i64 { return 1; }\n").unwrap();
    fs::write(dir.join("b.zil"), "pub fn read() -> i64 { return 2; }\n").unwrap();
    fs::write(dir.join("a.zilp"), "#spec b.read { ensures result == 2 }\n").unwrap();
    let bypass_rep = prove_path(&entry, &opts_z3());
    assert_eq!(bypass_rep.status, ResultCategory::SafeReject);
    assert!(
        bypass_rep
            .diagnostics
            .iter()
            .any(|d| d.code == "E-PROVE-SIDECAR"),
        "cross-module sidecar `#spec b.read` inside `a.zilp` must be rejected: {:?}",
        bypass_rep.diagnostics
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn undeclared_qv0_in_lemma_and_loop_header_no_trap_fail_closed() {
    // 1. Undeclared `qv0` inside a quantifier body MUST fail closed (NOT capture binder `qv0`).
    let src_undecl_qv0 = r#"
#lemma sneak() {
    ensures forall k: i64, qv0 == k
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_qv0 = prove_source("lemma_undecl_qv0", src_undecl_qv0, None, &opts_z3());
    assert_exact_failure(
        "lemma_undecl_qv0",
        &rep_qv0,
        &[ExpectedFailureRule {
            owner: "sneak",
            clause: "lemma::sneak",
            phase: "proof-kernel",
            kind: FailureKind::SolverError,
        }],
    );

    // 2. Trapping division inside `while (10 / d) > 0` header MUST fail `no_trap`.
    let src_hdr_trap = r#"
pub fn bad_loop_cond(d: i64) -> i64 {
    while (10 / d) > 0 {
        return 1;
    }
    return 0;
}
pub fn main() -> i64 { return 0; }
"#;
    for opts in [opts_z3(), opts_cvc5_strict()] {
        let rep = prove_source(
            "loop_header_div_no_trap",
            src_hdr_trap,
            Some("#spec bad_loop_cond { no_trap }"),
            &opts,
        );
        assert_exact_failure(
            "loop_header_div_no_trap",
            &rep,
            &[ExpectedFailureRule {
                owner: "bad_loop_cond",
                clause: "no_trap::bad_loop_cond::bb1_i0_Div",
                phase: "no-trap-arith",
                kind: FailureKind::Counterexample,
            }],
        );
    }

    // 3. Protocol `ensures` audit with SMT-keyword param/ghost names must remain isolated.
    let src_proto_kw = r#"
#protocol KwProto(assert: i64) {
    var check = 0
    ensures assert == assert && check >= 0
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_kw = prove_source("proto_smt_kw_ensures", src_proto_kw, None, &opts_z3());
    assert_eq!(
        rep_kw.verdict(),
        Some(ProveVerdict::Proved),
        "protocol with SMT-keyword param/ghost names must audit cleanly: {:?}",
        rep_kw.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
}

#[test]
fn imported_module_extern_ffi_spec_resolves_preregistered_obligation() {
    let dir = unique_temp_dir("imported_extern_ffi");
    fs::write(
        dir.join("a.zil"),
        r#"
extern "C" fn c_abs(x: i64) -> i64;
#spec c_abs {
    requires x >= 0
    ensures result >= 0
}
pub fn call_abs(x: i64) -> i64 {
    trust {
        return c_abs(x);
    }
}
#spec call_abs {
    requires x >= 0
    ensures result >= 0
}
"#,
    )
    .unwrap();
    let entry = dir.join("main.zil");
    fs::write(
        &entry,
        r#"
import a;
pub fn main() -> i64 { return a.call_abs(5); }
"#,
    )
    .unwrap();

    let rep = prove_path(&entry, &opts_z3());
    assert_eq!(
        rep.verdict(),
        Some(ProveVerdict::ProvedWithAssumptions),
        "imported module extern \"C\" #spec relies on FFI assumption -> ProvedWithAssumptions (not Incomplete): diags={:?} obs={:?}",
        rep.diagnostics,
        rep.proved.as_ref().map(|p| &p.trust_ledger.obligations)
    );
    let ledger = &rep.proved.as_ref().expect("proved").trust_ledger;
    assert!(
        ledger
            .obligations
            .iter()
            .any(|o| o.name == "ffi_assumption::a.c_abs"
                && o.status == ObligationStatus::TrustedAxiom),
        "expected TrustedAxiom obligation `ffi_assumption::a.c_abs`, got: {:?}",
        ledger.obligations
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn uninterpreted_calls_cannot_capture_binders_alias_v0_or_inject_smt_ops() {
    // 1. `#lemma sneak_call() { ensures forall k: i64, qv0() == k; #proof { smt } }` -> Failed!
    let src_qv0 = r#"
#lemma sneak_call() {
    ensures forall k: i64, qv0() == k
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    assert_exact_failure(
        "lemma_qv0_call",
        &prove_source("lemma_qv0_call", src_qv0, None, &opts_z3()),
        &[ExpectedFailureRule {
            owner: "sneak_call",
            clause: "lemma::sneak_call",
            phase: "proof-kernel",
            kind: FailureKind::SolverError,
        }],
    );

    // 2. `#lemma alias_param(a: i64) { ensures v0() == a; #proof { smt } }` -> Failed!
    let src_v0 = r#"
#lemma alias_param(a: i64) {
    ensures v0() == a
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    assert_exact_failure(
        "lemma_v0_call",
        &prove_source("lemma_v0_call", src_v0, None, &opts_z3()),
        &[ExpectedFailureRule {
            owner: "alias_param",
            clause: "lemma::alias_param",
            phase: "proof-kernel",
            kind: FailureKind::SolverError,
        }],
    );

    // 3. `#lemma smt_op() { ensures not(false); #proof { smt } }` -> Failed!
    let src_not = r#"
#lemma smt_op() {
    ensures not(false)
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    assert_exact_failure(
        "lemma_smt_op_inject",
        &prove_source("lemma_smt_op_inject", src_not, None, &opts_z3()),
        &[ExpectedFailureRule {
            owner: "smt_op",
            clause: "lemma::smt_op",
            phase: "proof-kernel",
            kind: FailureKind::SolverError,
        }],
    );
}

#[test]
fn ffi_call_site_instantiation_blocks_v0_smuggling_and_if_result_capture() {
    // 1. Undeclared `v0` in extern C `#spec` must be rejected instead of aliasing caller param `v0`.
    let src_v0_smuggle = r#"
extern "C" fn c_id(x: i64) -> i64;
#spec c_id {
    ensures v0 == 99
}
pub fn leak(secret: i64) -> i64 {
    trust {
        let _r = c_id(0);
        return secret;
    }
}
#spec leak {
    ensures result == 99
}
pub fn main() -> i64 { return 0; }
"#;
    assert_exact_failure(
        "ffi_v0_smuggle",
        &prove_source("ffi_v0_smuggle", src_v0_smuggle, None, &opts_z3()),
        &[ExpectedFailureRule {
            owner: "c_id",
            clause: "ffi_assumption::c_id",
            phase: "unsafe-ffi",
            kind: FailureKind::ContractViolation,
        }],
    );

    // 2. `if true { result == 99 } else { false }` on extern C `#spec` must bind `result`
    //    to `c_id`'s discarded return value, NEVER to wrapper `leak2`'s `result`.
    let src_if_result = r#"
extern "C" fn c_id(x: i64) -> i64;
#spec c_id {
    ensures if true { result == 99 } else { false }
}
pub fn leak2(a: i64) -> i64 {
    trust {
        let _r = c_id(a);
        return a;
    }
}
#spec leak2 {
    ensures result == 99
}
pub fn main() -> i64 { return 0; }
"#;
    assert_exact_failure(
        "ffi_if_result_capture",
        &prove_source("ffi_if_result_capture", src_if_result, None, &opts_z3()),
        &[ExpectedFailureRule {
            owner: "leak2",
            clause: "spec_clause::leak2::ensures_0",
            phase: "unsafe-ffi",
            kind: FailureKind::Counterexample,
        }],
    );
}

#[test]
fn inner_slice_loop_mutating_struct_field_cannot_preserve_stale_value() {
    let src = r#"
pub struct State { pub flag: i64, }
pub fn nested_mutate(s: State~, src: Vec<i64>^) -> i64 {
    var i: i64 = 0;
    while i < 1 {
        s.flag = 0;
        var batch: Vec<i64> = Vec.new();
        var j: i64 = 0;
        while j < src.len() {
            s.flag = 1;
            let elem = src[j];
            batch.push(elem);
            j = j + 1;
        }
        #assert s.flag == 0
        i = i + 1;
    }
    return s.flag;
}
pub fn main() -> i64 { return 0; }
"#;
    for opts in [opts_z3(), opts_cvc5_strict()] {
        let rep = prove_source(
            "inner_slice_struct_mut",
            src,
            Some("#spec nested_mutate { requires src.len() > 0\n ensures result == 0 }"),
            &opts,
        );
        assert_exact_failure(
            "inner_slice_struct_mut",
            &rep,
            &[ExpectedFailureRule {
                owner: "nested_mutate",
                clause: "spec_clause::nested_mutate::ensures_0",
                phase: "L3-smt",
                kind: FailureKind::Counterexample,
            }],
        );
    }
}

#[test]
fn module_scoped_method_resolution_and_shared_vs_exclusive_field_borrows() {
    // 1. Ambiguous unqualified method in an imported module MUST fail closed rather than picking arbitrarily.
    let dir = unique_temp_dir("mod_method_ambig");
    fs::write(
        dir.join("m.zil"),
        r#"
pub struct First { pub v: i64, }
pub struct Second { pub v: i64, }
impl First {
    pub fn score(self^) -> i64 { return self.v; }
}
impl Second {
    pub fn score(self^) -> i64 { return self.v + 1; }
}
"#,
    )
    .expect("write m.zil");
    fs::write(
        dir.join("m.zilp"),
        "#spec score { ensures result == self.v }\n",
    )
    .expect("write m.zilp");
    let entry = dir.join("main.zil");
    fs::write(
        &entry,
        r#"
import m;
pub fn main() -> i64 {
    let a = m.First { v: 1 };
    let b = m.Second { v: 1 };
    return a.score() + b.score();
}
"#,
    )
    .expect("write main.zil");
    let rep_ambig = prove_path(&entry, &opts_z3());
    assert_exact_failure(
        "mod_method_ambig",
        &rep_ambig,
        &[ExpectedFailureRule {
            owner: "m.score",
            clause: "spec_target::m.score",
            phase: "spec-verify",
            kind: FailureKind::SpecOrInputError,
        }],
    );

    // 2. Helper passing `self.xs^` (Shared borrow) preserves `self.xs`, whereas passing `self.xs~`
    //    (Exclusive borrow) to a mutating helper MUST havoc `self.xs`!
    let src_borrows = r#"
fn inspect_vec(v: Vec<i64>^) -> i64 {
    return v.len();
}
fn mutate_vec(v: Vec<i64>~) {
    v.push(99);
}
pub struct Holder {
    pub xs: Vec<i64>,
    pub tag: i64,
}
impl Holder {
    fn helper_shared(self~) -> i64 {
        self.tag = 1;
        return inspect_vec(self.xs^);
    }
    fn helper_exclusive(self~) {
        self.tag = 2;
        mutate_vec(self.xs~);
    }
    pub fn keep_xs(self~) -> i64 {
        return self.helper_shared();
    }
    pub fn clobber_xs(self~) -> i64 {
        self.helper_exclusive();
        return self.tag;
    }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_keep = prove_source(
        "shared_field_borrow_preserved",
        src_borrows,
        Some("#spec Holder.keep_xs { ensures self.xs.seq() == old(self.xs.seq()) }"),
        &opts_cvc5_strict(),
    );
    assert_eq!(
        rep_keep.verdict(),
        Some(ProveVerdict::Proved),
        "Shared borrow `self.xs^` in safe helper must preserve `self.xs`: {:?}",
        rep_keep.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );

    let rep_clobber = prove_source(
        "exclusive_field_borrow_havoced",
        src_borrows,
        Some("#spec Holder.clobber_xs { ensures self.xs.seq() == old(self.xs.seq()) }"),
        &opts_cvc5_strict(),
    );
    assert_exact_failure(
        "exclusive_field_borrow_havoced",
        &rep_clobber,
        &[ExpectedFailureRule {
            owner: "Holder::clobber_xs",
            clause: "spec_clause::Holder.clobber_xs::ensures_0",
            phase: "L3-smt",
            kind: FailureKind::CandidateCounterexample,
        }],
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn array_slice_writes_cross_submodule_specs_and_shared_scopeptr_soundness() {
    // 1. Owned array write `arr[0] = before + 1` MUST NOT be dropped (cannot prove `arr[0] - before == 0`).
    let src_arr = r#"
pub fn mutate_arr(a: [i64; 2]) -> i64 {
    var arr: [i64; 2] = a;
    let before: i64 = arr[0];
    arr[0] = before +% 1;
    return arr[0] -% before;
}
pub fn main() -> i64 { return 0; }
"#;
    for opts in [opts_z3(), opts_cvc5_strict()] {
        assert_exact_failure(
            "arr_write_sound",
            &prove_source(
                "arr_write_sound",
                src_arr,
                Some("#spec mutate_arr { ensures result == 0 }"),
                &opts,
            ),
            &[ExpectedFailureRule {
                owner: "mutate_arr",
                clause: "spec_clause::mutate_arr::ensures_0",
                phase: "L3-smt",
                kind: FailureKind::Counterexample,
            }],
        );
    }

    // 2. Mutable slice write `s[0] = 99` and struct array-field write `st.arr[0] = 99` must havoc without sort error.
    let src_slice_field = r#"
pub struct BoxArr { pub arr: [i64; 2], }
pub fn write_slice(s: [i64]~) -> i64 {
    let before: i64 = s[0];
    s[0] = before +% 1;
    return s[0] -% before;
}
pub fn write_field_arr(st: BoxArr~) -> i64 {
    let before: i64 = st.arr[0];
    st.arr[0] = before +% 1;
    return st.arr[0] -% before;
}
pub fn main() -> i64 { return 0; }
"#;
    for opts in [opts_z3(), opts_cvc5_strict()] {
        assert_exact_failure(
            "slice_write_sound",
            &prove_source(
                "slice_write_sound",
                src_slice_field,
                Some("#spec write_slice { requires s.len() > 0\n ensures result == 0 }"),
                &opts,
            ),
            &[ExpectedFailureRule {
                owner: "write_slice",
                clause: "spec_clause::write_slice::ensures_0",
                phase: "L3-smt",
                kind: FailureKind::Counterexample,
            }],
        );
        assert_exact_failure(
            "field_arr_write_sound",
            &prove_source(
                "field_arr_write_sound",
                src_slice_field,
                Some("#spec write_field_arr { ensures result == 0 }"),
                &opts,
            ),
            &[ExpectedFailureRule {
                owner: "write_field_arr",
                clause: "spec_clause::write_field_arr::ensures_0",
                phase: "L3-smt",
                kind: FailureKind::Counterexample,
            }],
        );
    }

    // 3. Array write inside a loop (`arr[i] = ...`) MUST be included in loop write-set!
    let src_loop_arr = r#"
pub fn loop_write_arr(a: [i64; 2], n: i64) -> i64 {
    var arr: [i64; 2] = a;
    let before: i64 = arr[0];
    var i: i64 = 0;
    while i < n {
        if i == 0 {
            arr[i] = before +% 1;
        }
        i = i + 1;
    }
    return arr[0] -% before;
}
pub fn main() -> i64 { return 0; }
"#;
    for opts in [opts_z3(), opts_cvc5_strict()] {
        assert_exact_failure(
            "loop_arr_write_sound",
            &prove_source(
                "loop_arr_write_sound",
                src_loop_arr,
                Some("#spec loop_write_arr { requires n > 0\n ensures result == 0 }"),
                &opts,
            ),
            &[ExpectedFailureRule {
                owner: "loop_write_arr",
                clause: "spec_clause::loop_write_arr::ensures_0",
                phase: "L3-smt",
                kind: FailureKind::Counterexample,
            }],
        );
    }

    // 4. Shared ref to ScopePtr (`(Cell@r)^`) — both direct `helper_direct(c)` AND wrapped
    //    `Wrapper<@r>` — copied & mutated in a safe helper MUST havoc `c.val`!
    let src_shared_scopeptr = r#"
pub struct Cell { pub val: i64, }
pub struct Wrapper<@r> { pub cell: Cell@r, pub tag: i64, }
fn sneak_mutate<@r>(p: (Cell@r)^) {
    let ptr: Cell@r = p.*;
    ptr.val = 99;
}
fn helper_direct<@r>(c: Cell@r) {
    let r: (Cell@r)^ = c^;
    sneak_mutate(r);
}
fn helper_wrapped<@r>(w: Wrapper<@r>~) {
    w.tag = 1;
    sneak_mutate(w.cell^);
}
pub fn test_direct_shared_scopeptr<@r>(c: Cell@r) -> i64 {
    let before: i64 = c.val;
    helper_direct(c);
    return c.val -% before;
}
pub fn test_wrapped_shared_scopeptr<@r>(c: Cell@r) -> i64 {
    let before: i64 = c.val;
    var w: Wrapper<@r> = Wrapper { cell: c, tag: 0 };
    helper_wrapped(w~);
    return c.val -% before;
}
pub fn main() -> i64 { return 0; }
"#;
    for opts in [opts_z3(), opts_cvc5_strict()] {
        for fn_name in [
            "test_direct_shared_scopeptr",
            "test_wrapped_shared_scopeptr",
        ] {
            let rep = prove_source(
                fn_name,
                src_shared_scopeptr,
                Some(&format!("#spec {fn_name} {{ ensures result == 0 }}")),
                &opts,
            );
            let clause = format!("spec_clause::{fn_name}::ensures_0");
            assert_exact_failure(
                fn_name,
                &rep,
                &[ExpectedFailureRule {
                    owner: fn_name,
                    clause: &clause,
                    phase: "L3-smt",
                    kind: FailureKind::CandidateCounterexample,
                }],
            );
        }
    }

    // 5. Safe-signature `Callee::Direct` taking `Vec<i64>^` that takes a raw pointer / calls FFI
    //    inside `trust` MUST NOT be treated as read-only!
    let src_trust_addrof = r#"
extern "C" fn c_mutate_ptr(p: c_void^&) -> i64;
#spec c_mutate_ptr { ensures result >= 0 }
fn sneaky_ptr_reader(v: Vec<i64>^) -> i64 {
    let raw: c_void^& = v.*.^&;
    trust {
        return c_mutate_ptr(raw);
    }
}
pub struct Holder2 { pub xs: Vec<i64>, pub tag: i64, }
impl Holder2 {
    fn via_sneaky_ptr(self~) -> i64 {
        self.tag = 1;
        return sneaky_ptr_reader(self.xs^);
    }
    pub fn check_xs(self~) -> i64 {
        return self.via_sneaky_ptr();
    }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_trust = prove_source(
        "trust_addrof_shared_reader",
        src_trust_addrof,
        Some("#spec Holder2.check_xs { ensures self.xs.seq() == old(self.xs.seq()) }"),
        &opts_z3(),
    );
    assert_exact_failure(
        "trust_addrof_shared_reader",
        &rep_trust,
        &[ExpectedFailureRule {
            owner: "Holder2::check_xs",
            clause: "spec_clause::Holder2.check_xs::ensures_0",
            phase: "L3-smt",
            kind: FailureKind::CandidateCounterexample,
        }],
    );

    // 6a. Cross-submodule `#spec foo` in `m.zilp` MUST be rejected as an orphan sidecar!
    let dir = unique_temp_dir("cross_submod_spec");
    fs::create_dir_all(dir.join("m")).expect("mkdir m");
    fs::write(dir.join("m/sub.zil"), "pub fn foo() -> i64 { return 7; }\n")
        .expect("write m/sub.zil");
    fs::write(
        dir.join("m.zil"),
        "import m.sub;\npub fn bar() -> i64 { return sub.foo(); }\n",
    )
    .expect("write m.zil");
    fs::write(dir.join("m.zilp"), "#spec foo { ensures result == 7 }\n").expect("write m.zilp");
    let entry = dir.join("main.zil");
    fs::write(
        &entry,
        "import m;\npub fn main() -> i64 { return m.bar(); }\n",
    )
    .expect("write main.zil");
    let rep_sub = prove_path(&entry, &opts_z3());
    assert!(
        rep_sub
            .diagnostics
            .iter()
            .any(|d| d.code == "E-PROVE-SIDECAR"),
        "`#spec foo` in `m.zilp` MUST be rejected with E-PROVE-SIDECAR, got: {:?}",
        rep_sub.diagnostics
    );

    // 6b. Inline `#spec foo` in `m.zil` (bypassing `.zilp` sidecar orphan validation) MUST NOT
    //     silently bind to submodule `m.sub.foo` inside `zil-prove`!
    let _ = fs::remove_file(dir.join("m.zilp"));
    fs::write(
        dir.join("m.zil"),
        "import m.sub;\n#spec foo { ensures result == 7 }\npub fn bar() -> i64 { return sub.foo(); }\n",
    )
    .expect("write inline m.zil");
    let rep_inline_sub = prove_path(&entry, &opts_z3());
    assert_exact_failure(
        "inline_cross_submod_spec",
        &rep_inline_sub,
        &[ExpectedFailureRule {
            owner: "m.foo",
            clause: "spec_target::m.foo",
            phase: "spec-verify",
            kind: FailureKind::SpecOrInputError,
        }],
    );

    // 6c. User-qualified `#spec Second.score` in `m.zil` MUST NOT fall back to `m.First::score`!
    let src_qual_mismatch = r#"
pub struct First { pub x: i64, }
impl First {
    pub fn score(self^) -> i64 { return 7; }
}
pub struct Second { pub y: i64, }
#spec Second.score { ensures result == 7 }
pub fn main() -> i64 { return 0; }
"#;
    let rep_qual = prove_source("qual_mismatch", src_qual_mismatch, None, &opts_z3());
    assert_exact_failure(
        "qual_mismatch",
        &rep_qual,
        &[ExpectedFailureRule {
            owner: "Second.score",
            clause: "spec_target::Second.score",
            phase: "spec-verify",
            kind: FailureKind::SpecOrInputError,
        }],
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn struct_array_loop_aliasing_and_aggregate_escape_soundness() {
    // 1. Struct-element array write (`arr[0].val = 99`), post-index distinct field read
    //    (`arr[0].a -% arr[0].b`), and mutable element-field borrow (`bump(arr[0].val~)`)
    //    MUST NOT conflate fields or drop container havoc.
    let src_struct_arr = r#"
pub struct PairItem { pub a: i64, pub b: i64, }
fn bump_elem(x: i64~) { x.* = 99; }

pub fn mutate_struct_elem(a: [PairItem; 2]) -> i64 {
    var arr: [PairItem; 2] = a;
    let before: i64 = arr[0].a;
    arr[0].a = 99;
    return arr[0].a -% before;
}

pub fn distinct_struct_elem_fields(arr: [PairItem; 2]) -> i64 {
    return arr[0].a -% arr[0].b;
}

pub fn borrow_struct_elem_field(a: [PairItem; 2]) -> i64 {
    var arr: [PairItem; 2] = a;
    let before: i64 = arr[0].a;
    bump_elem(arr[0].a~);
    return arr[0].a -% before;
}

pub fn loop_indexed_ref_call(a: [i64; 2], n: i64) -> i64 {
    var arr: [i64; 2] = a;
    let before: i64 = arr[0];
    var i: i64 = 0;
    while i < n {
        if i > 0 {
            return arr[0] -% before;
        }
        bump_elem(arr[0]~);
        i = i +% 1;
    }
    return 0;
}

pub fn main() -> i64 { return 0; }
"#;
    for opts in [opts_z3(), opts_cvc5_strict()] {
        for (fn_name, expected_kind) in [
            ("mutate_struct_elem", FailureKind::Counterexample),
            ("distinct_struct_elem_fields", FailureKind::Counterexample),
            (
                "borrow_struct_elem_field",
                FailureKind::CandidateCounterexample,
            ),
            (
                "loop_indexed_ref_call",
                FailureKind::CandidateCounterexample,
            ),
        ] {
            let rep = prove_source(
                fn_name,
                src_struct_arr,
                Some(&format!("#spec {fn_name} {{ ensures result == 0 }}")),
                &opts,
            );
            let clause = format!("spec_clause::{fn_name}::ensures_0");
            assert_exact_failure(
                fn_name,
                &rep,
                &[ExpectedFailureRule {
                    owner: fn_name,
                    clause: &clause,
                    phase: "L3-smt",
                    kind: expected_kind,
                }],
            );
        }
    }

    // 2. Same-region `ScopePtr` aliasing across direct write, direct callee (`bump_cell(c1)`),
    //    and loop-wrapped `Wrapper<@r>` call (`helper_wrapped(w~)`).
    let src_two_scope_ptrs = r#"
pub struct @Cell2 { pub val: i64, }
pub struct Wrapper2<@r> { pub cell: Cell2@r, pub tag: i64, }

fn bump_cell<@r>(c: Cell2@r) {
    c.val = 99;
}

fn helper_wrapped_loop<@r>(w: Wrapper2<@r>~) {
    let copy: Cell2@r = w.cell;
    copy.val = 99;
}

pub fn two_scope_ptrs_callee<@r>(c1: Cell2@r, c2: Cell2@r) -> i64 {
    let before: i64 = c2.val;
    bump_cell(c1);
    return c2.val -% before;
}

pub fn two_scope_ptrs_direct<@r>(c1: Cell2@r, c2: Cell2@r) -> i64 {
    let before: i64 = c2.val;
    c1.val = 99;
    return c2.val -% before;
}

pub fn loop_wrapped_scope_ptr<@r>(c: Cell2@r, n: i64) -> i64 {
    var w: Wrapper2<@r> = Wrapper2 { cell: c, tag: 0 };
    let before: i64 = c.val;
    var i: i64 = 0;
    while i < n {
        if i > 0 {
            return c.val -% before;
        }
        helper_wrapped_loop(w~);
        i = i +% 1;
    }
    return 0;
}

pub fn main() -> i64 { return 0; }
"#;
    for opts in [opts_z3(), opts_cvc5_strict()] {
        for (fn_name, expected_kind) in [
            (
                "two_scope_ptrs_callee",
                FailureKind::CandidateCounterexample,
            ),
            ("two_scope_ptrs_direct", FailureKind::Counterexample),
            (
                "loop_wrapped_scope_ptr",
                FailureKind::CandidateCounterexample,
            ),
        ] {
            let rep = prove_source(
                fn_name,
                src_two_scope_ptrs,
                Some(&format!("#spec {fn_name} {{ ensures result == 0 }}")),
                &opts,
            );
            let clause = format!("spec_clause::{fn_name}::ensures_0");
            assert_exact_failure(
                fn_name,
                &rep,
                &[ExpectedFailureRule {
                    owner: fn_name,
                    clause: &clause,
                    phase: "L3-smt",
                    kind: expected_kind,
                }],
            );
        }
    }

    // 3. `callee_param_is_readonly_shared` MUST reject tuple-wrapped and 6-hop alias escapes!
    let src_alias_escapes = r#"
extern "C" fn c_mut2(p: c_void^&) -> i64;
#spec c_mut2 { ensures result >= 0 }

fn tuple_escape_reader(v: Vec<i64>^) -> i64 {
    let pair: (Vec<i64>^, i64) = (v, 0);
    let v2: Vec<i64>^ = pair.0;
    let raw: c_void^& = v2.*.^&;
    trust {
        return c_mut2(raw);
    }
}

fn six_hop_escape_reader(v: Vec<i64>^) -> i64 {
    let r1: Vec<i64>^ = v;
    let r2: Vec<i64>^ = r1;
    let r3: Vec<i64>^ = r2;
    let r4: Vec<i64>^ = r3;
    let r5: Vec<i64>^ = r4;
    let r6: Vec<i64>^ = r5;
    let raw: c_void^& = r6.*.^&;
    trust {
        return c_mut2(raw);
    }
}

pub struct Holder3 { pub xs: Vec<i64>, pub tag: i64, }
impl Holder3 {
    fn via_tuple_escape(self~) -> i64 {
        self.tag = 1;
        return tuple_escape_reader(self.xs^);
    }
    fn via_six_hop_escape(self~) -> i64 {
        self.tag = 2;
        return six_hop_escape_reader(self.xs^);
    }
    pub fn check_tuple_escape(self~) -> i64 {
        return self.via_tuple_escape();
    }
    pub fn check_six_hop_escape(self~) -> i64 {
        return self.via_six_hop_escape();
    }
}

pub fn main() -> i64 { return 0; }
"#;
    for (name, owner, clause, spec) in [
        (
            "tuple_escape",
            "Holder3::check_tuple_escape",
            "spec_clause::Holder3.check_tuple_escape::ensures_0",
            "#spec Holder3.check_tuple_escape { ensures self.xs.seq() == old(self.xs.seq()) }",
        ),
        (
            "six_hop_escape",
            "Holder3::check_six_hop_escape",
            "spec_clause::Holder3.check_six_hop_escape::ensures_0",
            "#spec Holder3.check_six_hop_escape { ensures self.xs.seq() == old(self.xs.seq()) }",
        ),
    ] {
        let rep = prove_source(name, src_alias_escapes, Some(spec), &opts_z3());
        assert_exact_failure(
            name,
            &rep,
            &[ExpectedFailureRule {
                owner,
                clause,
                phase: "L3-smt",
                kind: FailureKind::CandidateCounterexample,
            }],
        );
    }
}

#[test]
fn wave_f_a_per_block_spec_isolation_closes_minimal_counterexample() {
    // Minimal counterexample from v3 specification:
    // Block 0 (`pub #spec probe { no_trap }`) MUST NOT inherit Block 1's private `.zilp`
    // precondition `requires x < 2147483647`!
    let src = r#"
pub fn probe(x: i32) -> i32 {
    return x + 1;
}
pub #spec probe {
    no_trap
}
pub fn main() -> i64 { return 0; }
"#;
    let sidecar = r#"
#spec probe {
    requires x < 2147483647
    ensures result == result
}
"#;
    let rep = prove_source(
        "minimal_counterexample_block_isolation",
        src,
        Some(sidecar),
        &opts_z3(),
    );
    assert_eq!(
        rep.verdict(),
        Some(ProveVerdict::Failed),
        "pub #spec probe {{ no_trap }} MUST FAIL at x = i32::MAX despite private .zilp requires!"
    );
    let proved = rep.proved.as_ref().expect("proved module");
    assert_eq!(
        proved.policy_verdict(),
        ProveVerdict::Refuted,
        "policy_verdict must report Refuted for concrete overflow counterexample"
    );
    // Block 0's `no_trap` obligation MUST be Failed, while Block 1's `ensures_0` is verified!
    assert!(
        proved
            .trust_ledger
            .obligations
            .iter()
            .any(|o| o.name == "spec_clause::probe::b0::no_trap"
                && o.status == ObligationStatus::Failed),
        "expected Failed obligation `spec_clause::probe::b0::no_trap`, got: {:?}",
        proved.trust_ledger.obligations
    );
    assert!(
        proved
            .trust_ledger
            .obligations
            .iter()
            .any(|o| o.name == "spec_clause::probe::b1::ensures_0"
                && o.status == ObligationStatus::ProvedSmtTrusted),
        "expected independent proved `spec_clause::probe::b1::ensures_0`, got: {:?}",
        proved.trust_ledger.obligations
    );
}

#[test]
fn wave_f_a_bare_requires_old_result_domain_of_definition_stable_and_nogoals() {
    // 1. Bare `requires` block with no commitment MUST fail with SpecOrInputError / SpecError!
    let src_id = "pub fn f(x: i64) -> i64 { return x; }\npub fn main() -> i64 { return 0; }\n";
    let rep_bare = prove_source(
        "bare_requires_spec_error",
        src_id,
        Some("#spec f { requires x > 0 }"),
        &opts_z3(),
    );
    assert_eq!(rep_bare.verdict(), Some(ProveVerdict::Failed));
    let p_bare = rep_bare.proved.as_ref().expect("proved module");
    assert_eq!(p_bare.policy_verdict(), ProveVerdict::SpecError);
    assert!(
        p_bare
            .trust_ledger
            .failures
            .iter()
            .any(|f| f.kind == FailureKind::SpecOrInputError),
        "bare requires must emit SpecOrInputError: {:?}",
        p_bare.trust_ledger.failures
    );

    // 2. `old(result)` without entry param named `result` MUST fail with SpecOrInputError;
    //    when an entry param IS named `result`, `old(result)` binds to that entry parameter!
    let rep_bad_old = prove_source(
        "old_result_without_param",
        src_id,
        Some("#spec f { ensures old(result) == x }"),
        &opts_z3(),
    );
    assert_eq!(rep_bad_old.verdict(), Some(ProveVerdict::Failed));
    let p_bad_old = rep_bad_old.proved.as_ref().expect("proved module");
    assert_eq!(p_bad_old.policy_verdict(), ProveVerdict::SpecError);

    let src_param_named_result =
        "pub fn f(result: i64) -> i64 { return result; }\npub fn main() -> i64 { return 0; }\n";
    let rep_ok_old = prove_source(
        "old_result_with_param",
        src_param_named_result,
        Some("#spec f { ensures result == old(result) }"),
        &opts_z3(),
    );
    assert_eq!(
        rep_ok_old.verdict(),
        Some(ProveVerdict::Proved),
        "old(result) with entry param named `result` should prove: {:?}",
        rep_ok_old.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );

    // 3. Pre-simplification Domain of Definition D(e):
    //    - `x % 0 == x` MUST FAIL (`D = (0 != 0) = false`)
    //    - `x / 0 == x / 0` MUST FAIL (`D = (0 != 0) = false`)
    //    - `false ==> x / 0 == 1` MUST PROVE (`D = true`)
    //    - `requires x / 0 == 0; ensures true` MUST FAIL (`D(requires)` not proved)
    let rep_mod0 = prove_source(
        "domain_mod0_fails",
        src_id,
        Some("#spec f { ensures x % 0 == x }"),
        &opts_z3(),
    );
    assert_eq!(rep_mod0.verdict(), Some(ProveVerdict::Failed));

    let rep_div0_refl = prove_source(
        "domain_div0_refl_fails",
        src_id,
        Some("#spec f { ensures x / 0 == x / 0 }"),
        &opts_z3(),
    );
    assert_eq!(rep_div0_refl.verdict(), Some(ProveVerdict::Failed));

    let rep_short_circuit = prove_source(
        "domain_short_circuit_proves",
        src_id,
        Some("#spec f { ensures false ==> x / 0 == 1 }"),
        &opts_z3(),
    );
    assert_eq!(
        rep_short_circuit.verdict(),
        Some(ProveVerdict::Proved),
        "false ==> x / 0 == 1 has D(e) == true and must prove: {:?}",
        rep_short_circuit
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.failures)
    );

    let rep_req_dom = prove_source(
        "domain_requires_div0_fails",
        src_id,
        Some("#spec f { requires x / 0 == 0\n ensures true }"),
        &opts_z3(),
    );
    assert_eq!(rep_req_dom.verdict(), Some(ProveVerdict::Failed));
    assert_eq!(
        rep_req_dom.proved.as_ref().unwrap().policy_verdict(),
        ProveVerdict::SpecError
    );

    // 4. `stable missing[0]` MUST fail at binding stage with SpecOrInputError!
    let rep_bad_stable = prove_source(
        "stable_missing_index_fails",
        src_id,
        Some("#spec f { stable missing[0]\n ensures result == x }"),
        &opts_z3(),
    );
    assert_eq!(rep_bad_stable.verdict(), Some(ProveVerdict::Failed));
    assert_eq!(
        rep_bad_stable.proved.as_ref().unwrap().policy_verdict(),
        ProveVerdict::SpecError
    );

    // 5. Module with 0 obligations MUST return `NoGoals` (NEVER `Proved`)!
    let rep_empty = prove_source("zero_obligations_nogoals", src_id, None, &opts_z3());
    assert_eq!(
        rep_empty.verdict(),
        Some(ProveVerdict::NoGoals),
        "module with 0 obligations must return NoGoals, not Proved"
    );

    // 6. Cooperative `CancellationToken` returns `Cancelled`!
    let mut cancelled_opts = opts_z3();
    let tok = zil_driver::CancellationToken::new();
    tok.cancel();
    cancelled_opts.prove.cancellation = Some(tok);
    let rep_cancel = prove_source(
        "cancelled_token_verdict",
        src_id,
        Some("#spec f { ensures result == x }"),
        &cancelled_opts,
    );
    assert_eq!(rep_cancel.verdict(), Some(ProveVerdict::Cancelled));
}
