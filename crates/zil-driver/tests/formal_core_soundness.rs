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
    CompilationSession, CompileOptions, FrontendResult, ObligationStatus, ProveCliOptions,
    ProveOptions, ProveVerdict, SmtSolver, Stage, compile_path, prove_path, prove_source,
    prove_verified,
};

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
        assert_eq!(
            rep.verdict(),
            Some(ProveVerdict::Failed),
            "field-last must fail on {:?} (strict={})",
            opts.prove.solver,
            opts.prove.strict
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
        assert_eq!(rep.verdict(), Some(ProveVerdict::Failed));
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
        assert_eq!(
            rep.verdict(),
            Some(ProveVerdict::Failed),
            "quant-generated must fail on {:?} (strict={})",
            opts.prove.solver,
            opts.prove.strict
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
            ProveVerdict::Proved,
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
            ProveVerdict::Proved,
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
            ProveVerdict::Proved,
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
            assert_eq!(
                rep.verdict(),
                Some(expected),
                "case `{name}` failed on {:?} (strict={}): {:?}",
                opts.prove.solver,
                opts.prove.strict,
                rep.proved.as_ref().map(|p| &p.trust_ledger.failures)
            );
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
    assert_eq!(rep_no_stable.verdict(), Some(ProveVerdict::Failed));

    let rep_stable = prove_source(
        "loop_yield_stable",
        src_loop_yield,
        Some(
            "#spec scan_loop { requires n > 0\n stable catalog.value\n ensures result == old(catalog.value) }",
        ),
        &opts_cvc5_strict(),
    );
    assert_eq!(rep_stable.verdict(), Some(ProveVerdict::Proved));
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
        assert_eq!(rep.verdict(), Some(ProveVerdict::Failed));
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
        assert_eq!(rep.verdict(), Some(ProveVerdict::Failed));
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
    assert_eq!(rep.verdict(), Some(ProveVerdict::Failed));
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
    assert_eq!(rep_vac.verdict(), Some(ProveVerdict::Failed));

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
        Some(ProveVerdict::Proved),
        "axiom_disclosed failed: diags={:?} failures={:?}",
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
