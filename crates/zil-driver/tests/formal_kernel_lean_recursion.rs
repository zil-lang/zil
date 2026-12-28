#![cfg(feature = "formal")]

//! Track F Wave F-B2 end-to-end integration tests running REAL `cvc5` + Alethe
//! AND REAL `lean` (`4.37.1`), covering:
//! - Item 01: `u64::MAX` (`FormalInt`) inline & sidecar, `refl` type-checking & unknown symbols
//! - Item 02: Pre-simplification Domain of Definition `D(e)` in `refl` and `smt` (`div`/`mod` 0, OOB, short-circuit)
//! - Item 03: Machine-integer quantifier bounds (`u8` `255` vs `256`) and witness domain checking
//! - Item 05: IEEE-754 `f32`/`f64` `refl` non-reflexivity (`NaN != NaN`)
//! - Item 12: Real per-root `StrictLean` verification (`#lemma` + `#spec`), fail-closed coverage,
//!   `#check` + `#print axioms`, `sorry`/`axiom` rejection, and `verify_lean_disk_receipt_live`
//! - Item 15: F4 recursive `#model` legality (mutual/self recursion, well-founded `even`/`odd`,
//!   removed decrease basis, unrelated target isolation) & F5 unified `#lemma`/`#law` Tarjan SCC
//! - §7.1: Transitive per-lemma assumption taint tracking (`#axiom` -> `L1` -> `L2`)

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use zil_driver::{
    FailureKind, ObligationStatus, ProofPolicy, ProveCliOptions, ProveVerdict, SmtSolver,
    VerificationLevel, prove_path, prove_source,
};
use zil_prove::{
    ComparatorError, LeanProofReceipt, export_lean_module, resolve_lean_binary, run_lean_verifier,
    verify_lean_disk_receipt_live, verify_lean_receipt,
};

fn unique_temp_dir(label: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("zil_f_b2_{label}_{}_{}", std::process::id(), id));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn opts_strict_hybrid() -> ProveCliOptions {
    let mut o = ProveCliOptions::default();
    o.prove.level = VerificationLevel::Smt;
    o.prove.solver = SmtSolver::Cvc5;
    o.prove.strict = true;
    o.prove.policy = Some(ProofPolicy::StrictHybrid);
    o
}

fn opts_strict_lean(lean_dir: PathBuf) -> ProveCliOptions {
    let mut o = ProveCliOptions::default();
    o.prove.level = VerificationLevel::Lean;
    o.prove.solver = SmtSolver::Cvc5;
    o.prove.strict = true;
    o.prove.policy = Some(ProofPolicy::StrictLean);
    o.prove.export_lean_dir = Some(lean_dir);
    o
}

// ============================================================================
// Item 01: Exact u64::MAX (inline & sidecar), refl type safety & unknown symbols
// ============================================================================

#[test]
fn item01_u64_max_inline_sidecar_and_refl_typing_soundness() {
    let opts = opts_strict_hybrid();

    // 1. Buggy function returning 0 vs `ensures result == 18446744073709551615` MUST FAIL (inline).
    let bad_inline = r#"
pub fn max_u64_bug() -> u64 {
    return 0;
}
#spec max_u64_bug {
    ensures result == 18446744073709551615
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_bad = prove_source("item01_bad_inline", bad_inline, None, &opts);
    assert_eq!(
        rep_bad.verdict(),
        Some(ProveVerdict::Failed),
        "returning 0 for u64::MAX spec MUST fail"
    );

    // 2. Buggy function returning 0 vs `ensures result == 18446744073709551615` MUST FAIL (sidecar).
    let tmp = unique_temp_dir("item01_sidecar");
    let main_zil = tmp.join("main.zil");
    let main_zilp = tmp.join("main.zilp");
    fs::write(
        &main_zil,
        "pub fn max_u64_bug() -> u64 { return 0; }\npub fn main() -> i64 { return 0; }\n",
    )
    .expect("write main.zil");
    fs::write(
        &main_zilp,
        "#spec max_u64_bug {\n    ensures result == 18446744073709551615\n}\n",
    )
    .expect("write main.zilp");
    let rep_sidecar_bad = prove_path(&main_zil, &opts);
    assert_eq!(
        rep_sidecar_bad.verdict(),
        Some(ProveVerdict::Failed),
        "sidecar u64::MAX spec mismatch MUST fail"
    );

    // 3. Genuine function returning `18446744073709551615` MUST PASS under strict cvc5+Alethe!
    let good_inline = r#"
pub fn max_u64_ok() -> u64 {
    return 18446744073709551615;
}
#spec max_u64_ok {
    ensures result == 18446744073709551615
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_good = prove_source("item01_good_inline", good_inline, None, &opts);
    assert_eq!(
        rep_good.verdict(),
        Some(ProveVerdict::Proved),
        "genuine u64::MAX must prove cleanly: {:?}",
        rep_good.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );

    // 4. `refl` MUST NOT prove `18446744073709551615 == 0`.
    let bad_u64_refl = r#"
#lemma u64_max_eq_zero() {
    ensures 18446744073709551615 == 0
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_refl1 = prove_source("item01_bad_u64_refl", bad_u64_refl, None, &opts);
    assert_eq!(rep_refl1.verdict(), Some(ProveVerdict::Failed));

    // 5. `refl` MUST REJECT ill-typed `true + 1 == true + 1`!
    let bad_bool_add = r#"
#lemma bool_plus_int(b: bool) {
    ensures b + 1 == b + 1
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_refl2 = prove_source("item01_bad_bool_add", bad_bool_add, None, &opts);
    assert_eq!(
        rep_refl2.verdict(),
        Some(ProveVerdict::Failed),
        "ill-typed `b + 1 == b + 1` MUST be rejected by refl"
    );

    // 6. `refl` MUST REJECT undeclared identifier `ghost_unknown == ghost_unknown`!
    let bad_undecl = r#"
#lemma undeclared_refl(x: i64) {
    ensures ghost_unknown == ghost_unknown
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_refl3 = prove_source("item01_bad_undecl", bad_undecl, None, &opts);
    assert_eq!(
        rep_refl3.verdict(),
        Some(ProveVerdict::Failed),
        "undeclared identifier in refl MUST be rejected"
    );

    // 7. `refl` MUST REJECT unknown parameter type `NonexistentType`!
    let bad_ty = r#"
#lemma unknown_ty_refl(x: NonexistentType) {
    ensures x == x
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_refl4 = prove_source("item01_bad_ty", bad_ty, None, &opts);
    assert_eq!(
        rep_refl4.verdict(),
        Some(ProveVerdict::Failed),
        "unknown parameter type in refl MUST be rejected"
    );

    let _ = fs::remove_dir_all(&tmp);
}

// ============================================================================
// Item 02: Pre-simplification Domain of Definition D(e) in refl and smt
// ============================================================================

#[test]
fn item02_domain_of_definition_in_refl_and_smt() {
    let opts = opts_strict_hybrid();

    // 1. `x % 0 == x` MUST FAIL.
    let bad_mod0 = r#"
#lemma mod_zero(x: i64) {
    ensures x % 0 == x
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    assert_eq!(
        prove_source("item02_mod0", bad_mod0, None, &opts).verdict(),
        Some(ProveVerdict::Failed)
    );

    // 2. `x / 0 == x / 0` via `refl` MUST FAIL (`D(x / 0)` is false!).
    let bad_div0_refl = r#"
#lemma div_zero_refl(x: i64) {
    ensures x / 0 == x / 0
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    assert_eq!(
        prove_source("item02_div0_refl", bad_div0_refl, None, &opts).verdict(),
        Some(ProveVerdict::Failed),
        "`x / 0 == x / 0` MUST NOT pass via refl"
    );

    // 3. `arr[999] == arr[999]` via `refl` MUST FAIL (out-of-bounds index!).
    let bad_oob_refl = r#"
#lemma oob_arr_refl(arr: [i64; 4]) {
    ensures arr[999] == arr[999]
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    assert_eq!(
        prove_source("item02_oob_refl", bad_oob_refl, None, &opts).verdict(),
        Some(ProveVerdict::Failed),
        "out-of-bounds `arr[999] == arr[999]` MUST NOT pass via refl"
    );

    // 4. Short-circuit guarded `false ==> x / 0 == 1` MUST PASS!
    let good_sc = r#"
#lemma short_circuit_div0(x: i64) {
    ensures false ==> x / 0 == 1
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_sc = prove_source("item02_good_sc", good_sc, None, &opts);
    assert_eq!(
        rep_sc.verdict(),
        Some(ProveVerdict::Proved),
        "short-circuit guarded `false ==> x / 0 == 1` must pass: {:?}",
        rep_sc.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );

    // 5. Explicitly guarded `requires y != 0` with `x / y == x / y` via `refl` MUST PASS!
    let good_guarded_refl = r#"
#lemma guarded_div_refl(x: i64, y: i64) {
    requires y != 0 && !(x == -9223372036854775808 && y == -1)
    ensures x / y == x / y
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_gr = prove_source("item02_good_guarded_refl", good_guarded_refl, None, &opts);
    assert_eq!(
        rep_gr.verdict(),
        Some(ProveVerdict::Proved),
        "guarded `x / y == x / y` via refl must pass: {:?}",
        rep_gr.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
}

// ============================================================================
// Item 03: Machine-integer quantifier bounds & witness domain obligations
// ============================================================================

#[test]
fn item03_typed_quantifiers_and_witness_domain() {
    let opts_strict = opts_strict_hybrid();
    let mut opts_cvc5 = ProveCliOptions::default();
    opts_cvc5.prove.level = VerificationLevel::Smt;
    opts_cvc5.prove.solver = SmtSolver::Cvc5;
    opts_cvc5.prove.strict = false;
    let mut opts_z3 = opts_cvc5.clone();
    opts_z3.prove.solver = SmtSolver::Z3;

    // 1. `exists i: u8, i == 255` MUST PASS under real cvc5 and z3!
    //    (Note: cvc5 1.1.2 has an upstream segfault in `--proof-format-mode=alethe` on
    //     existential quantifier instantiation proofs; our strict backend fails closed cleanly
    //     on solver crash, while non-strict cvc5/z3 prove the exact typed existential VC.)
    let ok_u8_255 = r#"
#lemma exists_u8_255() {
    ensures exists i: u8, i == 255
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    assert_eq!(
        prove_source("item03_u8_255_cvc5", ok_u8_255, None, &opts_cvc5).verdict(),
        Some(ProveVerdict::Proved),
        "exists i: u8, i == 255 must pass under real cvc5"
    );
    assert_eq!(
        prove_source("item03_u8_255_z3", ok_u8_255, None, &opts_z3).verdict(),
        Some(ProveVerdict::Proved),
        "exists i: u8, i == 255 must pass under real z3"
    );

    // 1b. Parameter-level `u8` domain bounds (`i: u8 ==> 0 <= i && i <= 255`) MUST PASS
    //     under `StrictHybrid` (real cvc5 + Alethe)!
    let ok_u8_param = r#"
#lemma u8_param_bounds(i: u8) {
    ensures 0 <= i && i <= 255
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    assert_eq!(
        prove_source("item03_u8_param", ok_u8_param, None, &opts_strict).verdict(),
        Some(ProveVerdict::Proved),
        "u8 parameter bounds must prove under strict cvc5+Alethe"
    );

    // 2. `exists i: u8, i == 256` MUST FAIL under StrictHybrid AND Z3 (outside u8 range 0..=255).
    let bad_u8_256 = r#"
#lemma exists_u8_256() {
    ensures exists i: u8, i == 256
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    assert_eq!(
        prove_source("item03_u8_256_strict", bad_u8_256, None, &opts_strict).verdict(),
        Some(ProveVerdict::Failed),
        "exists i: u8, i == 256 MUST fail under StrictHybrid"
    );
    assert_eq!(
        prove_source("item03_u8_256_z3", bad_u8_256, None, &opts_z3).verdict(),
        Some(ProveVerdict::Failed),
        "exists i: u8, i == 256 MUST fail under Z3"
    );

    // 3. Witness hiding div-by-zero (`exists x: i64, x == 1 || 1 / x == 1`) MUST FAIL!
    let bad_witness_div0 = r#"
#lemma exists_hiding_div0() {
    ensures exists x: i64, x == 1 || 1 / x == 1
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    assert_eq!(
        prove_source(
            "item03_bad_witness_div0",
            bad_witness_div0,
            None,
            &opts_strict
        )
        .verdict(),
        Some(ProveVerdict::Failed),
        "witness x==1 MUST NOT hide div-by-zero at x==0 under D(exists)"
    );

    // 4. Short-circuit guarded `exists x: i64, x != 0 && 1 / x == 1` MUST PASS!
    let ok_guarded_exists = r#"
#lemma exists_guarded_div() {
    ensures exists x: i64, x != 0 && 1 / x == 1
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_ge = prove_source(
        "item03_ok_guarded_exists",
        ok_guarded_exists,
        None,
        &opts_cvc5,
    );
    assert_eq!(
        rep_ge.verdict(),
        Some(ProveVerdict::Proved),
        "short-circuit guarded exists must pass under real cvc5: {:?}",
        rep_ge.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
}

// ============================================================================
// Item 05: IEEE-754 Float `refl` non-reflexivity (`NaN != NaN`)
// ============================================================================

#[test]
fn item05_float_refl_without_nan_exclusion_rejected() {
    let opts = opts_strict_hybrid();

    let bad_f64_refl = r#"
#lemma f64_refl_bad(x: f64) {
    ensures x == x
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    assert_eq!(
        prove_source("item05_f64_refl", bad_f64_refl, None, &opts).verdict(),
        Some(ProveVerdict::Failed),
        "f64 `x == x` via refl MUST be rejected when NaN is not excluded"
    );

    let bad_f32_refl = r#"
#lemma f32_refl_bad(x: f32) {
    ensures x == x
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    assert_eq!(
        prove_source("item05_f32_refl", bad_f32_refl, None, &opts).verdict(),
        Some(ProveVerdict::Failed),
        "f32 `x == x` via refl MUST be rejected when NaN is not excluded"
    );

    let bad_f64_smt = r#"
#lemma f64_smt_bad(x: f64) {
    ensures x == x
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    assert_eq!(
        prove_source("item05_f64_smt", bad_f64_smt, None, &opts).verdict(),
        Some(ProveVerdict::Failed),
        "f64 `x == x` via smt MUST be rejected (NaN != NaN)"
    );
}

// ============================================================================
// Item 12: Real Per-Root Lean 4.37.1 Verification, Coverage & Tamper Rejection
// ============================================================================

#[test]
fn item12_strict_lean_per_root_coverage_real_lean_and_tamper_rejection() {
    let lean_available = resolve_lean_binary().is_some();
    if std::env::var_os("ZIL_REQUIRE_LEAN").is_some() {
        assert!(
            lean_available,
            "ZIL_REQUIRE_LEAN is set, so real `lean` binary MUST be available on PATH"
        );
    }

    // 1. Failing `#spec` + irrelevant true `#lemma` under `StrictLean` MUST FAIL!
    let dir1 = unique_temp_dir("item12_fail_spec");
    let fail_spec_src = r#"
#lemma trivial_true() {
    ensures 1 + 1 == 2
    #proof { refl }
}
pub fn buggy_u64() -> u64 {
    return 0;
}
#spec buggy_u64 {
    ensures result == 18446744073709551615
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_fail = prove_source(
        "item12_fail_spec",
        fail_spec_src,
        None,
        &opts_strict_lean(dir1.clone()),
    );
    assert_eq!(
        rep_fail.verdict(),
        Some(ProveVerdict::Failed),
        "irrelevant true `#lemma` MUST NEVER mask a failing `#spec` under StrictLean!"
    );
    assert!(
        rep_fail
            .proved
            .as_ref()
            .expect("proved")
            .trust_ledger
            .verdict_for_policy(ProofPolicy::StrictLean)
            .is_failure(),
        "policy_verdict under StrictLean must be failure"
    );

    // 2. Unsupported `#spec` (contains loop) + irrelevant true `#lemma` under `StrictLean` MUST be Incomplete!
    let dir2 = unique_temp_dir("item12_unsup_spec");
    let unsup_spec_src = r#"
#lemma trivial_true() {
    ensures 1 + 1 == 2
    #proof { refl }
}
pub fn count_to_two() -> i64 {
    var i: i64 = 0;
    while i < 2 {
        i = i + 1;
    }
    return i;
}
#spec count_to_two {
    ensures result == 2
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_unsup = prove_source(
        "item12_unsup_spec",
        unsup_spec_src,
        None,
        &opts_strict_lean(dir2.clone()),
    );
    let p_unsup = rep_unsup
        .proved
        .as_ref()
        .unwrap_or_else(|| panic!("proved: diags={:?}", rep_unsup.diagnostics));
    assert_eq!(
        rep_unsup.verdict(),
        Some(ProveVerdict::Incomplete),
        "unsupported loop `#spec` + true `#lemma` under StrictLean MUST be Incomplete (obligations={:?})",
        p_unsup.trust_ledger.obligations
    );
    assert_eq!(
        p_unsup
            .trust_ledger
            .verdict_for_policy(ProofPolicy::StrictLean),
        ProveVerdict::Incomplete
    );

    // 3. Genuine supported `#lemma` AND supported `#spec` (with `u8`/`u64`/`i64` & `no_trap`)
    //    MUST PASS under `StrictLean` when REAL `lean` is available, and MUST fail closed as
    //    `Incomplete` (NEVER `Proved`) when `lean` is absent!
    let dir3 = unique_temp_dir("item12_good_strict_lean");
    let good_strict_lean_src = r#"
#lemma u8_upper_bound(x: u8) {
    ensures x <= 255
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
pub fn exact_u64_max() -> u64 {
    return 18446744073709551615;
}
#spec exact_u64_max {
    ensures result == 18446744073709551615
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_good = prove_source(
        "item12_good_strict_lean",
        good_strict_lean_src,
        None,
        &opts_strict_lean(dir3.clone()),
    );
    let p_good = rep_good.proved.as_ref().expect("proved");
    let expected_good_verdict = if lean_available {
        ProveVerdict::Proved
    } else {
        ProveVerdict::Incomplete
    };
    assert_eq!(
        rep_good.verdict(),
        Some(expected_good_verdict),
        "StrictLean verdict mismatch (lean_available={lean_available})! failures={:?}, obligations={:?}",
        p_good.trust_ledger.failures,
        p_good.trust_ledger.obligations
    );
    assert_eq!(
        p_good
            .trust_ledger
            .verdict_for_policy(ProofPolicy::StrictLean),
        expected_good_verdict
    );
    // Every exported Lean theorem MUST contain real `#check (@... : ...)` AND `#print axioms ...`
    assert!(
        p_good.exported_lean.len() >= 4,
        "expected >=4 exported Lean theorems (lemma + no_trap + 2 ensures), got {}",
        p_good.exported_lean.len()
    );
    for thm in &p_good.exported_lean {
        assert!(
            thm.lean_source.contains("#check (@"),
            "missing `#check (@...)` in {}",
            thm.file_path.display()
        );
        assert!(
            thm.lean_source.contains("#print axioms "),
            "missing `#print axioms` in {}",
            thm.file_path.display()
        );
    }

    // 4. Forged disk receipt (`exit_code: 0, executed_lean_binary: true`) on a FALSE theorem
    //    MUST be rejected by `verify_lean_disk_receipt_live` (NonZeroExit when lean installed,
    //    LeanBinaryNotFound when lean absent — NEVER Ok)!
    let dir4 = unique_temp_dir("item12_forged_disk");
    let false_src = r#"
#lemma false_thm(x: i64) {
    ensures x == x + 1
    #proof { smt }
}
"#;
    let su = zil_base::SourceUnit::new(
        zil_base::FileId(10),
        zil_base::ModuleId(10),
        "false_disk.zil",
        false_src,
    );
    let parsed = zil_syntax::parse(&su);
    assert!(parsed.is_ok());
    let spec = zil_prove::lower_spec_module("false_disk", &parsed.module, &[]).expect("lower");
    let exported_false = export_lean_module(&spec, &dir4).expect("export");
    let false_thm = &exported_false[0];
    let forged_receipt = LeanProofReceipt {
        theorem_name: false_thm.name.clone(),
        checked_statement: false_thm.canonical_statement.clone(),
        checked_defs_fp: false_thm.transitive_defs_fp.clone(),
        checked_file_sha256: false_thm.lean_source_sha256.clone(),
        used_axioms: Vec::new(),
        exit_code: 0,
        executed_lean_binary: true,
    };
    let live_res = verify_lean_disk_receipt_live(false_thm, &forged_receipt, None);
    if lean_available {
        assert!(
            matches!(live_res, Err(ComparatorError::NonZeroExit { .. })),
            "forged disk receipt for a FALSE theorem MUST be rejected by live Lean recheck! got {live_res:?}"
        );
    } else {
        assert!(
            live_res.is_err(),
            "forged disk receipt MUST fail closed when lean is absent! got {live_res:?}"
        );
    }

    // 5. Injecting `axiom cheat : False` or removing `#check` from `.lean` file MUST be rejected!
    let good_thm = &p_good.exported_lean[0];
    let mut axiom_thm = good_thm.clone();
    axiom_thm.lean_source = format!("axiom cheat : False\n{}\n", good_thm.lean_source);
    axiom_thm.lean_source_sha256 =
        zil_base::Fingerprint::of(axiom_thm.lean_source.as_bytes()).to_hex();
    fs::write(&axiom_thm.file_path, &axiom_thm.lean_source).expect("write axiom file");
    let axiom_receipt = LeanProofReceipt {
        theorem_name: axiom_thm.name.clone(),
        checked_statement: axiom_thm.canonical_statement.clone(),
        checked_defs_fp: axiom_thm.transitive_defs_fp.clone(),
        checked_file_sha256: axiom_thm.lean_source_sha256.clone(),
        used_axioms: Vec::new(),
        exit_code: 0,
        executed_lean_binary: true,
    };
    assert!(
        matches!(
            verify_lean_receipt(&axiom_thm, &axiom_receipt),
            Err(ComparatorError::ForbiddenAxiom { .. })
        ),
        "injected `axiom cheat` in `.lean` file MUST be rejected!"
    );
    assert!(
        run_lean_verifier(&axiom_thm).is_err(),
        "run_lean_verifier must reject injected `axiom`!"
    );

    let _ = fs::remove_dir_all(&dir1);
    let _ = fs::remove_dir_all(&dir2);
    let _ = fs::remove_dir_all(&dir3);
    let _ = fs::remove_dir_all(&dir4);
}

// ============================================================================
// Item 15: F4 Recursive `#model` Legality & F5 Cyclic `#lemma`/`#law` SCC
// ============================================================================

#[test]
fn item15_recursive_model_legality_and_cyclic_lemmas() {
    let opts = opts_strict_hybrid();

    // 1. Contradictory mutual recursion (`a() = !b()`, `b() = a()`) MUST BE REJECTED as SpecError!
    let contradictory_mutual = r#"
#model fn a() -> bool { !b() }
#model fn b() -> bool { a() }
#lemma boom() {
    ensures a() == a()
    #proof { refl }
}
pub fn ok_fn(x: i64) -> i64 {
    return x;
}
#spec ok_fn {
    ensures result == x
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_cm = prove_source("item15_contradictory", contradictory_mutual, None, &opts);
    let p_cm = rep_cm.proved.as_ref().expect("proved");
    assert_eq!(rep_cm.verdict(), Some(ProveVerdict::Failed));
    assert_eq!(
        p_cm.trust_ledger
            .verdict_for_policy(ProofPolicy::StrictHybrid),
        ProveVerdict::SpecError,
        "contradictory mutual recursion must classify as SpecError; failures={:?}",
        p_cm.trust_ledger.failures
    );
    assert!(
        p_cm.trust_ledger
            .failures
            .iter()
            .any(|f| f.phase == "model-wf" && f.kind == FailureKind::SpecOrInputError),
        "expected model-wf SpecOrInputError failure: {:?}",
        p_cm.trust_ledger.failures
    );
    // Unrelated valid target `ok_fn` in the same module MUST remain cleanly proved!
    assert!(
        p_cm.trust_ledger
            .obligations
            .iter()
            .any(|o| o.name.contains("ok_fn") && o.status == ObligationStatus::ProvedAlethe),
        "unrelated valid target ok_fn must stay unaffected: {:?}",
        p_cm.trust_ledger.obligations
    );

    // 2. Non-terminating self-reference `#model fn a() -> bool { a() }` MUST BE REJECTED!
    let self_loop_model = r#"
#model fn loop_a() -> bool { loop_a() }
#lemma self_loop_use() {
    ensures loop_a() == loop_a()
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_sl = prove_source("item15_self_loop", self_loop_model, None, &opts);
    assert_eq!(rep_sl.verdict(), Some(ProveVerdict::Failed));
    assert_eq!(
        rep_sl
            .proved
            .as_ref()
            .expect("proved")
            .trust_ledger
            .verdict_for_policy(ProofPolicy::StrictHybrid),
        ProveVerdict::SpecError
    );

    // 3. Well-founded mutual recursion (`even_u(n: u64)` <-> `odd_u(n - 1)` when `n != 0`) MUST PASS!
    let good_mutual_model = r#"
#model fn even_u(n: u64) -> bool {
    if n == 0 { true } else { odd_u(n - 1) }
}
#model fn odd_u(n: u64) -> bool {
    if n == 0 { false } else { even_u(n - 1) }
}
#lemma even_four() {
    ensures even_u(4) == true
    #proof { refl }
}
#lemma odd_three() {
    ensures odd_u(3) == true
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_gm = prove_source("item15_good_mutual", good_mutual_model, None, &opts);
    assert_eq!(
        rep_gm.verdict(),
        Some(ProveVerdict::Proved),
        "well-founded mutual recursion even_u/odd_u must pass: {:?}",
        rep_gm.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );

    // 4. Removing the `n == 0` guard (decreasing basis) MUST BE REJECTED (never pass via refl)!
    let bad_no_guard_model = r#"
#model fn even_bad(n: u64) -> bool {
    odd_bad(n - 1)
}
#model fn odd_bad(n: u64) -> bool {
    if n == 0 { false } else { even_bad(n - 1) }
}
#lemma even_bad_use() {
    ensures even_bad(4) == even_bad(4)
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_ng = prove_source("item15_no_guard", bad_no_guard_model, None, &opts);
    assert_eq!(
        rep_ng.verdict(),
        Some(ProveVerdict::Failed),
        "recursive model with base-case guard removed MUST be rejected!"
    );

    // 5. Bare circular `#lemma` (`l1` <-> `l2`) MUST BE REJECTED as KernelViolation!
    let cyclic_lemmas = r#"
#lemma l1(x: i64) {
    ensures x == x + 1
    #proof { apply l2(x) }
}
#lemma l2(x: i64) {
    ensures x == x + 1
    #proof { apply l1(x) }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_cl = prove_source("item15_cyclic_lemmas", cyclic_lemmas, None, &opts);
    let p_cl = rep_cl.proved.as_ref().expect("proved");
    assert_eq!(rep_cl.verdict(), Some(ProveVerdict::Failed));
    assert!(
        p_cl.trust_ledger
            .failures
            .iter()
            .any(|f| f.kind == FailureKind::KernelViolation),
        "circular lemmas L1 <-> L2 must trigger KernelViolation: {:?}",
        p_cl.trust_ledger.failures
    );

    // 6. Valid well-founded inductive `#lemma` with `decreases` MUST PASS!
    let good_wf_lemma = r#"
#lemma sum_nonneg(n: u64) {
    decreases n
    ensures 0 <= n
    #proof {
        cases n == 0 {
            true: { smt }
            false: { apply sum_nonneg(n - 1) }
        }
    }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_wfl = prove_source("item15_good_wf_lemma", good_wf_lemma, None, &opts);
    assert_eq!(
        rep_wfl.verdict(),
        Some(ProveVerdict::Proved),
        "valid well-founded decreasing lemma must pass: {:?}",
        rep_wfl.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );

    // 7. Ordinary non-model infinite loop in ZIL code MUST NOT be rejected as an illegal `#model`!
    let normal_loop = r#"
pub fn forever() -> i64 {
    loop {
    }
}
#lemma unrelated_ok() {
    ensures 2 + 2 == 4
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_nl = prove_source("item15_normal_loop", normal_loop, None, &opts);
    assert_eq!(
        rep_nl.verdict(),
        Some(ProveVerdict::Proved),
        "ordinary non-model infinite loop must NOT cause a model-wf error: {:?}",
        rep_nl.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
}

// ============================================================================
// §7.1: Per-Lemma Transitive Assumption Taint Tracking
// ============================================================================

#[test]
fn section7_1_transitive_assumption_taint_never_becomes_untainted_proved() {
    let opts = opts_strict_hybrid();

    let tainted_src = r#"
#axiom cheat(x: i64) {
    ensures x == x + 1
}
#lemma l1(x: i64) {
    ensures x == x + 1
    #proof { apply cheat(x) }
}
#lemma l2(y: i64) {
    ensures y == y + 1
    #proof { apply l1(y) }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep = prove_source("taint_chain", tainted_src, None, &opts);
    let proved = rep.proved.as_ref().expect("proved");
    assert_eq!(
        rep.verdict(),
        Some(ProveVerdict::ProvedWithAssumptions),
        "axiom-tainted lemma chain MUST yield ProvedWithAssumptions (NEVER Proved!): obligations={:?}, failures={:?}",
        proved.trust_ledger.obligations,
        proved.trust_ledger.failures
    );
    let l1 = proved
        .trust_ledger
        .obligations
        .iter()
        .find(|o| o.name == "lemma::l1")
        .expect("lemma::l1 recorded");
    assert!(
        l1.used_assumptions.contains("cheat"),
        "lemma::l1 must record `cheat` in used_assumptions: {:?}",
        l1.used_assumptions
    );
    let l2 = proved
        .trust_ledger
        .obligations
        .iter()
        .find(|o| o.name == "lemma::l2")
        .expect("lemma::l2 recorded");
    assert!(
        l2.used_assumptions.contains("cheat"),
        "lemma::l2 must transitively inherit `cheat` in used_assumptions: {:?}",
        l2.used_assumptions
    );
}
