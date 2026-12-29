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

    // 1. `exists i: u8, i == 255` MUST PASS under StrictHybrid, StrictLean (live Lean 4), cvc5, and z3!
    let ok_u8_255 = r#"
#lemma exists_u8_255() {
    ensures exists i: u8, i == 255
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_255_strict = prove_source("item03_u8_255_strict", ok_u8_255, None, &opts_strict);
    assert_eq!(
        rep_255_strict.verdict(),
        Some(ProveVerdict::Proved),
        "exists i: u8, i == 255 MUST pass under StrictHybrid: failures={:?}, obligations={:?}",
        rep_255_strict
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.failures),
        rep_255_strict
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.obligations),
    );
    let lean_available = resolve_lean_binary().is_some();
    if std::env::var_os("ZIL_REQUIRE_LEAN").is_some() {
        assert!(lean_available, "ZIL_REQUIRE_LEAN set but `lean` not found");
    }
    let dir_255 = unique_temp_dir("item03_u8_255_strict_lean");
    let rep_255_lean = prove_source(
        "item03_u8_255_strict_lean",
        ok_u8_255,
        None,
        &opts_strict_lean(dir_255.clone()),
    );
    let expected_lean_verdict = if lean_available {
        ProveVerdict::Proved
    } else {
        ProveVerdict::Incomplete
    };
    assert_eq!(
        rep_255_lean.verdict(),
        Some(expected_lean_verdict),
        "exists i: u8, i == 255 StrictLean verdict mismatch (lean_available={lean_available}): failures={:?}, obligations={:?}",
        rep_255_lean
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.failures),
        rep_255_lean
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.obligations),
    );
    let _ = fs::remove_dir_all(&dir_255);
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

// ============================================================================
// Track F Rework Stream 2: P0 #model Body Typing/Domain + Strict Item 03 + Lean Signed Rem
// ============================================================================

#[test]
fn rework_p0_model_body_binding_typing_return_type_and_domain_soundness() {
    let opts_hybrid = opts_strict_hybrid();
    let lean_available = resolve_lean_binary().is_some();
    if std::env::var_os("ZIL_REQUIRE_LEAN").is_some() {
        assert!(
            lean_available,
            "ZIL_REQUIRE_LEAN is set, so real `lean` binary MUST be available on PATH"
        );
    }

    // 1. `model-div0`: `#model fn foo(x: i64) -> i64 { x / 0 }` + `refl` MUST BE REJECTED
    //    under BOTH `StrictHybrid` AND `StrictLean`!
    let model_div0 = r#"
#model fn foo(x: i64) -> i64 { x / 0 }
#lemma eq(x: i64) {
    ensures foo(x) == foo(x)
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_div0_h = prove_source("rework_model_div0_h", model_div0, None, &opts_hybrid);
    let p_div0_h = rep_div0_h.proved.as_ref().expect("proved");
    assert_eq!(
        rep_div0_h.verdict(),
        Some(ProveVerdict::Failed),
        "model-div0 MUST fail under StrictHybrid"
    );
    assert_eq!(
        p_div0_h
            .trust_ledger
            .verdict_for_policy(ProofPolicy::StrictHybrid),
        ProveVerdict::SpecError,
        "model-div0 MUST classify as SpecError: {:?}",
        p_div0_h.trust_ledger.failures
    );
    let dir_div0 = unique_temp_dir("rework_model_div0_lean");
    let rep_div0_l = prove_source(
        "rework_model_div0_l",
        model_div0,
        None,
        &opts_strict_lean(dir_div0.clone()),
    );
    let p_div0_l = rep_div0_l.proved.as_ref().expect("proved");
    assert_eq!(
        rep_div0_l.verdict(),
        Some(ProveVerdict::Failed),
        "model-div0 MUST fail under StrictLean (NEVER exported as total Int.tdiv x 0!)"
    );
    assert!(
        p_div0_l.exported_lean.is_empty(),
        "invalid div0 model lemma MUST NOT be exported to Lean: {:?}",
        p_div0_l.exported_lean
    );

    // 2. `model-undeclared`: `#model fn foo(x: i64) -> i64 { not_declared(x) }` MUST BE REJECTED!
    let model_undecl = r#"
#model fn foo(x: i64) -> i64 { not_declared(x) }
#lemma eq(x: i64) {
    ensures foo(x) == foo(x)
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_undecl = prove_source("rework_model_undecl", model_undecl, None, &opts_hybrid);
    let p_undecl = rep_undecl.proved.as_ref().expect("proved");
    assert_eq!(rep_undecl.verdict(), Some(ProveVerdict::Failed));
    assert_eq!(
        p_undecl
            .trust_ledger
            .verdict_for_policy(ProofPolicy::StrictHybrid),
        ProveVerdict::SpecError,
        "model-undeclared MUST classify as SpecError: {:?}",
        p_undecl.trust_ledger.failures
    );

    // 3. `model-type-mismatch`: `#model fn foo(x: i64) -> i64 { true }` MUST BE REJECTED!
    let model_ty_mismatch = r#"
#model fn foo(x: i64) -> i64 { true }
#lemma eq(x: i64) {
    ensures foo(x) == foo(x)
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_ty = prove_source("rework_model_ty", model_ty_mismatch, None, &opts_hybrid);
    let p_ty = rep_ty.proved.as_ref().expect("proved");
    assert_eq!(rep_ty.verdict(), Some(ProveVerdict::Failed));
    assert_eq!(
        p_ty.trust_ledger
            .verdict_for_policy(ProofPolicy::StrictHybrid),
        ProveVerdict::SpecError,
        "model-type-mismatch MUST classify as SpecError: {:?}",
        p_ty.trust_ledger.failures
    );

    // 4. `model-b1-invalid`: `#model fn bad_wanted(xs: Seq<i64>, q: i64)` using `x.id` / undeclared `matches_query` MUST BE REJECTED!
    let model_b1_bad = r#"
#model fn bad_wanted(xs: Seq<i64>, q: i64) -> Seq<i64> {
    xs.filter(x => matches_query(x, q)).map(x => x.id)
}
#lemma eq(xs: Seq<i64>, q: i64) {
    ensures bad_wanted(xs, q) == bad_wanted(xs, q)
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_b1_bad = prove_source("rework_model_b1_bad", model_b1_bad, None, &opts_hybrid);
    assert_eq!(
        rep_b1_bad
            .proved
            .as_ref()
            .expect("proved")
            .trust_ledger
            .verdict_for_policy(ProofPolicy::StrictHybrid),
        ProveVerdict::SpecError,
        "model-b1-invalid MUST be rejected as SpecError"
    );

    // 4b. Even when `matches_query` IS declared, `.id` on `i64` MUST STILL BE REJECTED!
    let model_prim_field = r#"
#model fn matches_query(x: i64, q: i64) -> bool { x >= q }
#model fn bad_field(xs: Seq<i64>, q: i64) -> Seq<i64> {
    xs.filter(x => matches_query(x, q)).map(x => x.id)
}
#lemma eq(xs: Seq<i64>, q: i64) {
    ensures bad_field(xs, q) == bad_field(xs, q)
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_pf = prove_source(
        "rework_model_prim_field",
        model_prim_field,
        None,
        &opts_hybrid,
    );
    assert_eq!(
        rep_pf
            .proved
            .as_ref()
            .expect("proved")
            .trust_ledger
            .verdict_for_policy(ProofPolicy::StrictHybrid),
        ProveVerdict::SpecError,
        "field access `x.id` on `i64` in model body MUST be rejected as SpecError"
    );

    // 4c. Division by zero inside a lambda body (`xs.map(x => x / 0)`) MUST ALSO BE REJECTED!
    let model_lambda_div0 = r#"
#model fn bad_map(xs: Seq<i64>) -> Seq<i64> {
    xs.map(x => x / 0)
}
#lemma eq(xs: Seq<i64>) {
    ensures bad_map(xs) == bad_map(xs)
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_ld0 = prove_source(
        "rework_model_lambda_div0",
        model_lambda_div0,
        None,
        &opts_hybrid,
    );
    assert_eq!(
        rep_ld0
            .proved
            .as_ref()
            .expect("proved")
            .trust_ledger
            .verdict_for_policy(ProofPolicy::StrictHybrid),
        ProveVerdict::SpecError,
        "div0 inside model lambda body MUST be rejected as SpecError"
    );

    // 5. `model-valid`: `#model fn id_m(x: i64) -> i64 { x }` + `refl` MUST PASS
    //    under BOTH `StrictHybrid` AND `StrictLean` (real Lean 4.37.1; Incomplete when lean absent)!
    let model_valid = r#"
#model fn id_m(x: i64) -> i64 { x }
#lemma eq(x: i64) {
    ensures id_m(x) == id_m(x)
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_val_h = prove_source("rework_model_valid_h", model_valid, None, &opts_hybrid);
    assert_eq!(
        rep_val_h.verdict(),
        Some(ProveVerdict::Proved),
        "model-valid MUST pass under StrictHybrid: {:?}",
        rep_val_h.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
    let dir_val = unique_temp_dir("rework_model_valid_lean");
    let rep_val_l = prove_source(
        "rework_model_valid_l",
        model_valid,
        None,
        &opts_strict_lean(dir_val.clone()),
    );
    let expected_lean = if lean_available {
        ProveVerdict::Proved
    } else {
        ProveVerdict::Incomplete
    };
    assert_eq!(
        rep_val_l.verdict(),
        Some(expected_lean),
        "model-valid StrictLean verdict mismatch (lean_available={lean_available}): {:?}",
        rep_val_l.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );

    let _ = fs::remove_dir_all(&dir_div0);
    let _ = fs::remove_dir_all(&dir_val);
}

#[test]
fn rework_p1_item03_strict_exists_hybrid_and_lean() {
    let opts_hybrid = opts_strict_hybrid();
    let lean_available = resolve_lean_binary().is_some();
    if std::env::var_os("ZIL_REQUIRE_LEAN").is_some() {
        assert!(lean_available, "ZIL_REQUIRE_LEAN set but `lean` not found");
    }
    let expected_lean_ok = if lean_available {
        ProveVerdict::Proved
    } else {
        ProveVerdict::Incomplete
    };

    // 1. `item03-strict-255`: `exists i: u8, i == 255` -> Proved under BOTH StrictHybrid AND StrictLean!
    let src_255 = r#"
#lemma exists_u8_255() {
    ensures exists i: u8, i == 255
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_255_h = prove_source("item03_strict_255_h", src_255, None, &opts_hybrid);
    assert_eq!(
        rep_255_h.verdict(),
        Some(ProveVerdict::Proved),
        "item03-strict-255 MUST prove under StrictHybrid: {:?}",
        rep_255_h.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
    let dir_255 = unique_temp_dir("item03_strict_255_l");
    let rep_255_l = prove_source(
        "item03_strict_255_l",
        src_255,
        None,
        &opts_strict_lean(dir_255.clone()),
    );
    assert_eq!(
        rep_255_l.verdict(),
        Some(expected_lean_ok),
        "item03-strict-255 MUST prove under StrictLean (lean_available={lean_available}): failures={:?}, obligations={:?}",
        rep_255_l.proved.as_ref().map(|p| &p.trust_ledger.failures),
        rep_255_l
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.obligations)
    );

    // 2. `item03-strict-256`: `exists i: u8, i == 256` -> REJECTED under BOTH StrictHybrid AND StrictLean!
    let src_256 = r#"
#lemma exists_u8_256() {
    ensures exists i: u8, i == 256
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    assert_eq!(
        prove_source("item03_strict_256_h", src_256, None, &opts_hybrid).verdict(),
        Some(ProveVerdict::Failed),
        "item03-strict-256 MUST be rejected under StrictHybrid"
    );
    let dir_256 = unique_temp_dir("item03_strict_256_l");
    let rep_256_l = prove_source(
        "item03_strict_256_l",
        src_256,
        None,
        &opts_strict_lean(dir_256.clone()),
    );
    assert_eq!(
        rep_256_l.verdict(),
        Some(ProveVerdict::Failed),
        "item03-strict-256 MUST be rejected under StrictLean"
    );
    if lean_available {
        let p_256 = rep_256_l.proved.as_ref().expect("proved");
        assert!(
            p_256.trust_ledger.lean_checked_theorems.is_empty(),
            "Lean 4 MUST NOT prove `exists i: u8, i == 256`"
        );
    }

    // 3. `item03-strict-undef-witness`: `exists i: u8, i == 1 || (8 / i == 1)` -> REJECTED under BOTH!
    let src_undef = r#"
#lemma exists_u8_undef() {
    ensures exists i: u8, i == 1 || (8 / i == 1)
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    assert_eq!(
        prove_source("item03_strict_undef_h", src_undef, None, &opts_hybrid).verdict(),
        Some(ProveVerdict::Failed),
        "item03-strict-undef-witness MUST be rejected under StrictHybrid (div0 at i = 0)"
    );
    let dir_undef = unique_temp_dir("item03_strict_undef_l");
    let rep_undef_l = prove_source(
        "item03_strict_undef_l",
        src_undef,
        None,
        &opts_strict_lean(dir_undef.clone()),
    );
    assert_eq!(
        rep_undef_l.verdict(),
        Some(ProveVerdict::Failed),
        "item03-strict-undef-witness MUST be rejected under StrictLean (div0 at i = 0)"
    );
    if lean_available {
        let p_undef = rep_undef_l.proved.as_ref().expect("proved");
        assert!(
            p_undef.trust_ledger.lean_checked_theorems.is_empty(),
            "Lean 4 MUST NOT prove `exists i: u8, i == 1 || (8 / i == 1)` (pre-simplification D(exists) fails at i=0!)"
        );
    }

    let _ = fs::remove_dir_all(&dir_255);
    let _ = fs::remove_dir_all(&dir_256);
    let _ = fs::remove_dir_all(&dir_undef);
}

#[test]
fn rework_p0_lean_signed_rem_semantics() {
    let lean_available = resolve_lean_binary().is_some();
    if std::env::var_os("ZIL_REQUIRE_LEAN").is_some() {
        assert!(lean_available, "ZIL_REQUIRE_LEAN set but `lean` not found");
    }

    // 1. `lean-rem-literal`: `(-2147483648i32) % (-1i32)` is NORMAL (= 0), NOT trapping!
    //    So `ensures false` MUST BE REJECTED by Lean 4 under `StrictLean`!
    let rem_literal = r#"
pub fn f() -> i32 {
    return (-2147483648i32) % (-1i32);
}
#spec f {
    ensures false
}
pub fn main() -> i64 { return 0; }
"#;
    let dir_lit = unique_temp_dir("rework_lean_rem_literal");
    let rep_lit = prove_source(
        "rework_lean_rem_literal",
        rem_literal,
        None,
        &opts_strict_lean(dir_lit.clone()),
    );
    let p_lit = rep_lit.proved.as_ref().expect("proved");
    assert!(
        !p_lit.exported_lean.is_empty(),
        "expected exported Lean theorem for rem-literal"
    );
    if lean_available {
        assert_eq!(
            rep_lit.verdict(),
            Some(ProveVerdict::Failed),
            "rem-literal `ensures false` MUST FAIL under StrictLean!"
        );
        assert!(
            p_lit.trust_ledger.lean_checked_theorems.is_empty(),
            "Lean 4 MUST NOT prove `ensures false` on MIN % -1! lean_checked={:?}",
            p_lit.trust_ledger.lean_checked_theorems
        );
        assert!(
            p_lit
                .trust_ledger
                .failures
                .iter()
                .any(|f| f.phase == "lean4-comparator"),
            "expected lean4-comparator rejection on rem-literal: {:?}",
            p_lit.trust_ledger.failures
        );
    } else {
        assert_ne!(rep_lit.verdict(), Some(ProveVerdict::Proved));
    }

    // 2. `lean-rem-guard`: `if x == MIN { let r = x % -1; return 7; } return 42; ensures result == 42`
    //    MUST BE REJECTED by Lean 4 under `StrictLean` because `x == MIN` returns 7 (no trap)!
    let rem_guard = r#"
pub fn g(x: i32) -> i32 {
    if x == -2147483648i32 {
        let r = x % (-1i32);
        return 7i32;
    }
    return 42i32;
}
#spec g {
    ensures result == 42
}
pub fn main() -> i64 { return 0; }
"#;
    let dir_guard = unique_temp_dir("rework_lean_rem_guard");
    let rep_guard = prove_source(
        "rework_lean_rem_guard",
        rem_guard,
        None,
        &opts_strict_lean(dir_guard.clone()),
    );
    let p_guard = rep_guard.proved.as_ref().expect("proved");
    assert!(
        !p_guard.exported_lean.is_empty(),
        "expected exported Lean theorem for rem-guard"
    );
    if lean_available {
        assert_eq!(
            rep_guard.verdict(),
            Some(ProveVerdict::Failed),
            "rem-guard `ensures result == 42` MUST FAIL under StrictLean!"
        );
        assert!(
            p_guard.trust_ledger.lean_checked_theorems.is_empty(),
            "Lean 4 MUST NOT prove `result == 42` on rem-guard! lean_checked={:?}",
            p_guard.trust_ledger.lean_checked_theorems
        );
        assert!(
            p_guard
                .trust_ledger
                .failures
                .iter()
                .any(|f| f.phase == "lean4-comparator"),
            "expected lean4-comparator rejection on rem-guard: {:?}",
            p_guard.trust_ledger.failures
        );
    } else {
        assert_ne!(rep_guard.verdict(), Some(ProveVerdict::Proved));
    }

    // 3. `lean-rem-right`: `(-2147483648i32) % (-1i32) == 0` + `no_trap` MUST BE PROVED by Lean 4!
    let rem_right = r#"
pub fn h() -> i32 {
    return (-2147483648i32) % (-1i32);
}
#spec h {
    no_trap
    ensures result == 0
}
pub fn main() -> i64 { return 0; }
"#;
    let dir_right = unique_temp_dir("rework_lean_rem_right");
    let rep_right = prove_source(
        "rework_lean_rem_right",
        rem_right,
        None,
        &opts_strict_lean(dir_right.clone()),
    );
    let p_right = rep_right.proved.as_ref().expect("proved");
    assert_eq!(
        p_right.exported_lean.len(),
        2,
        "expected both no_trap and ensures_0 Lean theorems for rem-right"
    );
    if lean_available {
        assert_eq!(
            rep_right.verdict(),
            Some(ProveVerdict::Proved),
            "rem-right must achieve overall StrictLean Proved verdict: failures={:?}",
            p_right.trust_ledger.failures
        );
        assert_eq!(
            p_right.trust_ledger.lean_checked_theorems.len(),
            2,
            "Lean 4.37.1 MUST prove BOTH no_trap and result == 0 for MIN % -1! failures={:?}, exported={:#?}",
            p_right.trust_ledger.failures,
            p_right
                .exported_lean
                .iter()
                .map(|t| &t.lean_source)
                .collect::<Vec<_>>()
        );
        for rec in &p_right.trust_ledger.lean_checked_theorems {
            assert!(
                rec.proof_object_checked,
                "expected proof_object_checked on {}",
                rec.obligation
            );
            assert!(
                p_right.trust_ledger.obligations.iter().any(|ob| {
                    ob.name == rec.obligation && ob.status == ObligationStatus::ProvedLeanExternal
                }),
                "expected ProvedLeanExternal on {}: {:?}",
                rec.obligation,
                p_right.trust_ledger.obligations
            );
        }
    }

    // 4. `lean-rem-safe`: `requires y != 0; return x % y; no_trap` MUST BE PROVED by Lean 4!
    let rem_safe = r#"
pub fn safe_rem(x: i32, y: i32) -> i32 {
    return x % y;
}
#spec safe_rem {
    requires y != 0
    no_trap
}
pub fn main() -> i64 { return 0; }
"#;
    let dir_safe = unique_temp_dir("rework_lean_rem_safe");
    let rep_safe = prove_source(
        "rework_lean_rem_safe",
        rem_safe,
        None,
        &opts_strict_lean(dir_safe.clone()),
    );
    let p_safe = rep_safe.proved.as_ref().expect("proved");
    assert_eq!(
        p_safe.exported_lean.len(),
        1,
        "expected no_trap Lean theorem for rem-safe"
    );
    if lean_available {
        assert_eq!(
            rep_safe.verdict(),
            Some(ProveVerdict::Proved),
            "rem-safe must achieve overall StrictLean Proved verdict: failures={:?}",
            p_safe.trust_ledger.failures
        );
        assert_eq!(
            p_safe.trust_ledger.lean_checked_theorems.len(),
            1,
            "Lean 4.37.1 MUST prove `no_trap` on `requires y != 0; return x % y`! failures={:?}",
            p_safe.trust_ledger.failures
        );
        assert!(p_safe.trust_ledger.lean_checked_theorems[0].proof_object_checked);
        let safe_ob = &p_safe.trust_ledger.lean_checked_theorems[0].obligation;
        assert!(
            p_safe
                .trust_ledger
                .obligations
                .iter()
                .any(|ob| &ob.name == safe_ob && ob.status == ObligationStatus::ProvedLeanExternal),
            "expected ProvedLeanExternal on {safe_ob}: {:?}",
            p_safe.trust_ledger.obligations
        );
    }

    let _ = fs::remove_dir_all(&dir_lit);
    let _ = fs::remove_dir_all(&dir_guard);
    let _ = fs::remove_dir_all(&dir_right);
    let _ = fs::remove_dir_all(&dir_safe);
}

// ============================================================================
// Track F Round-2 Stream B: P0-3 #model Integer Ranges + P0-1 Lean Convert +
// P1 StrictLean #spec Existential Promotion
// ============================================================================

#[test]
fn rework_r2_p0_3_model_param_and_return_integer_ranges() {
    let opts_hybrid = opts_strict_hybrid();
    let lean_available = resolve_lean_binary().is_some();
    if std::env::var_os("ZIL_REQUIRE_LEAN").is_some() {
        assert!(lean_available, "ZIL_REQUIRE_LEAN set but `lean` not found");
    }
    let expected_lean_ok = if lean_available {
        ProveVerdict::Proved
    } else {
        ProveVerdict::Incomplete
    };

    // 1. Boss counterexample 1a: call-site argument out of declared `u8` parameter range (`smt`)
    let call_oob_smt = r#"
#model fn foo(x: u8) -> u8 { x }
#lemma eq() {
    ensures foo(256) == 256
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_oob_h = prove_source("r2_p0_3_call_oob_smt_h", call_oob_smt, None, &opts_hybrid);
    let p_oob_h = rep_oob_h.proved.as_ref().expect("proved");
    assert_eq!(
        rep_oob_h.verdict(),
        Some(ProveVerdict::Failed),
        "foo(256) == 256 MUST fail under StrictHybrid"
    );
    assert_eq!(
        p_oob_h.policy_verdict(),
        ProveVerdict::SpecError,
        "foo(256) == 256 MUST classify as SpecError: {:?}",
        p_oob_h.trust_ledger.failures
    );
    let dir_oob_smt = unique_temp_dir("r2_p0_3_call_oob_smt_l");
    let rep_oob_l = prove_source(
        "r2_p0_3_call_oob_smt_l",
        call_oob_smt,
        None,
        &opts_strict_lean(dir_oob_smt.clone()),
    );
    let p_oob_l = rep_oob_l.proved.as_ref().expect("proved");
    assert_eq!(
        rep_oob_l.verdict(),
        Some(ProveVerdict::Failed),
        "foo(256) == 256 MUST fail under StrictLean"
    );
    assert!(
        p_oob_l.trust_ledger.lean_checked_theorems.is_empty(),
        "Lean 4 MUST NOT verify foo(256) == 256"
    );

    // 2. Boss counterexample 1b: call-site argument out of range with `refl`
    let call_oob_refl = r#"
#model fn foo(x: u8) -> u8 { x }
#lemma eq_refl() {
    ensures foo(256) == foo(256)
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_refl_h = prove_source("r2_p0_3_call_oob_refl_h", call_oob_refl, None, &opts_hybrid);
    let p_refl_h = rep_refl_h.proved.as_ref().expect("proved");
    assert_eq!(
        rep_refl_h.verdict(),
        Some(ProveVerdict::Failed),
        "foo(256) == foo(256) with refl MUST fail under StrictHybrid"
    );
    assert_eq!(
        p_refl_h.policy_verdict(),
        ProveVerdict::SpecError,
        "foo(256) == foo(256) with refl MUST classify as SpecError: {:?}",
        p_refl_h.trust_ledger.failures
    );
    let dir_oob_refl = unique_temp_dir("r2_p0_3_call_oob_refl_l");
    let rep_refl_l = prove_source(
        "r2_p0_3_call_oob_refl_l",
        call_oob_refl,
        None,
        &opts_strict_lean(dir_oob_refl.clone()),
    );
    let p_refl_l = rep_refl_l.proved.as_ref().expect("proved");
    assert_eq!(
        rep_refl_l.verdict(),
        Some(ProveVerdict::Failed),
        "foo(256) == foo(256) with refl MUST fail under StrictLean"
    );
    assert!(
        p_refl_l.trust_ledger.lean_checked_theorems.is_empty(),
        "Lean 4 MUST NOT verify foo(256) == foo(256)"
    );

    // 3. Boss counterexample 2a: model body exceeds declared return `u8` range (`256`)
    let ret_oob_const = r#"
#model fn foo(x: u8) -> u8 { 256 }
#lemma eq() {
    ensures foo(1) == 256
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_ret_h = prove_source("r2_p0_3_ret_oob_const_h", ret_oob_const, None, &opts_hybrid);
    let p_ret_h = rep_ret_h.proved.as_ref().expect("proved");
    assert_eq!(rep_ret_h.verdict(), Some(ProveVerdict::Failed));
    assert_eq!(
        p_ret_h.policy_verdict(),
        ProveVerdict::SpecError,
        "model returning 256 as u8 MUST classify as SpecError: {:?}",
        p_ret_h.trust_ledger.failures
    );
    let dir_ret_const = unique_temp_dir("r2_p0_3_ret_oob_const_l");
    let rep_ret_l = prove_source(
        "r2_p0_3_ret_oob_const_l",
        ret_oob_const,
        None,
        &opts_strict_lean(dir_ret_const.clone()),
    );
    let p_ret_l = rep_ret_l.proved.as_ref().expect("proved");
    assert_eq!(rep_ret_l.verdict(), Some(ProveVerdict::Failed));
    assert_eq!(p_ret_l.policy_verdict(), ProveVerdict::SpecError);
    assert!(
        p_ret_l.exported_lean.is_empty(),
        "illegal return-range model MUST NOT be exported to Lean"
    );

    // 4. Boss counterexample 2b: `#model fn inc(x: u8) -> u8 { x + 1 }` overflows at `x = 255`
    let ret_oob_inc = r#"
#model fn inc(x: u8) -> u8 { x + 1 }
#lemma eq() {
    ensures inc(1) == 2
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_inc_h = prove_source("r2_p0_3_ret_oob_inc_h", ret_oob_inc, None, &opts_hybrid);
    let p_inc_h = rep_inc_h.proved.as_ref().expect("proved");
    assert_eq!(rep_inc_h.verdict(), Some(ProveVerdict::Failed));
    assert_eq!(
        p_inc_h.policy_verdict(),
        ProveVerdict::SpecError,
        "inc(x: u8) -> u8 {{ x + 1 }} MUST classify as SpecError: {:?}",
        p_inc_h.trust_ledger.failures
    );
    let dir_ret_inc = unique_temp_dir("r2_p0_3_ret_oob_inc_l");
    let rep_inc_l = prove_source(
        "r2_p0_3_ret_oob_inc_l",
        ret_oob_inc,
        None,
        &opts_strict_lean(dir_ret_inc.clone()),
    );
    let p_inc_l = rep_inc_l.proved.as_ref().expect("proved");
    assert_eq!(rep_inc_l.verdict(), Some(ProveVerdict::Failed));
    assert_eq!(p_inc_l.policy_verdict(), ProveVerdict::SpecError);
    assert!(p_inc_l.exported_lean.is_empty());

    // 5. Boss counterexample 2c: `#model fn neg_u8(x: i8) -> u8 { x }` underflows at `x = -1`
    let ret_oob_neg = r#"
#model fn neg_u8(x: i8) -> u8 { x }
#lemma eq() {
    ensures neg_u8(1) == 1
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_neg_h = prove_source("r2_p0_3_ret_oob_neg_h", ret_oob_neg, None, &opts_hybrid);
    let p_neg_h = rep_neg_h.proved.as_ref().expect("proved");
    assert_eq!(rep_neg_h.verdict(), Some(ProveVerdict::Failed));
    assert_eq!(p_neg_h.policy_verdict(), ProveVerdict::SpecError);

    // 6. Positive 1: `foo(255) == 255` -> Proved under BOTH StrictHybrid AND StrictLean!
    let ok_const = r#"
#model fn foo(x: u8) -> u8 { x }
#lemma ok() {
    ensures foo(255) == 255
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_ok_h = prove_source("r2_p0_3_ok_const_h", ok_const, None, &opts_hybrid);
    assert_eq!(
        rep_ok_h.verdict(),
        Some(ProveVerdict::Proved),
        "foo(255) == 255 MUST prove under StrictHybrid: {:?}",
        rep_ok_h.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
    let dir_ok_const = unique_temp_dir("r2_p0_3_ok_const_l");
    let rep_ok_l = prove_source(
        "r2_p0_3_ok_const_l",
        ok_const,
        None,
        &opts_strict_lean(dir_ok_const.clone()),
    );
    assert_eq!(
        rep_ok_l.verdict(),
        Some(expected_lean_ok),
        "foo(255) == 255 StrictLean mismatch: failures={:?}, exported={:?}",
        rep_ok_l.proved.as_ref().map(|p| &p.trust_ledger.failures),
        rep_ok_l.proved.as_ref().map(|p| p
            .exported_lean
            .iter()
            .map(|t| &t.lean_source)
            .collect::<Vec<_>>())
    );

    // 7. Positive 2: `ok_all(x: u8) { ensures foo(x) == x #proof { refl } }` -> Proved under BOTH!
    let ok_all = r#"
#model fn foo(x: u8) -> u8 { x }
#lemma ok_all(x: u8) {
    ensures foo(x) == x
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_all_h = prove_source("r2_p0_3_ok_all_h", ok_all, None, &opts_hybrid);
    assert_eq!(
        rep_all_h.verdict(),
        Some(ProveVerdict::Proved),
        "ok_all(x: u8) MUST prove under StrictHybrid: {:?}",
        rep_all_h.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );
    let dir_ok_all = unique_temp_dir("r2_p0_3_ok_all_l");
    let rep_all_l = prove_source(
        "r2_p0_3_ok_all_l",
        ok_all,
        None,
        &opts_strict_lean(dir_ok_all.clone()),
    );
    assert_eq!(
        rep_all_l.verdict(),
        Some(expected_lean_ok),
        "ok_all(x: u8) StrictLean mismatch: failures={:?}, exported={:?}",
        rep_all_l.proved.as_ref().map(|p| &p.trust_ledger.failures),
        rep_all_l.proved.as_ref().map(|p| p
            .exported_lean
            .iter()
            .map(|t| &t.lean_source)
            .collect::<Vec<_>>())
    );

    // 8. Positive 3: `clamp_inc(x: u8) -> u8 { if x < 255 { x + 1 } else { 255 } }` -> Proved!
    let ok_clamp = r#"
#model fn clamp_inc(x: u8) -> u8 {
    if x < 255 { x + 1 } else { 255 }
}
#lemma ok_clamp() {
    ensures clamp_inc(255) == 255
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_clamp_h = prove_source("r2_p0_3_ok_clamp_h", ok_clamp, None, &opts_hybrid);
    assert_eq!(
        rep_clamp_h.verdict(),
        Some(ProveVerdict::Proved),
        "clamp_inc(255) == 255 MUST prove under StrictHybrid: {:?}",
        rep_clamp_h
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.failures)
    );
    let dir_ok_clamp = unique_temp_dir("r2_p0_3_ok_clamp_l");
    let rep_clamp_l = prove_source(
        "r2_p0_3_ok_clamp_l",
        ok_clamp,
        None,
        &opts_strict_lean(dir_ok_clamp.clone()),
    );
    assert_eq!(
        rep_clamp_l.verdict(),
        Some(expected_lean_ok),
        "clamp_inc(255) == 255 StrictLean mismatch: failures={:?}, exported={:?}",
        rep_clamp_l
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.failures),
        rep_clamp_l.proved.as_ref().map(|p| p
            .exported_lean
            .iter()
            .map(|t| &t.lean_source)
            .collect::<Vec<_>>())
    );

    let _ = fs::remove_dir_all(&dir_oob_smt);
    let _ = fs::remove_dir_all(&dir_oob_refl);
    let _ = fs::remove_dir_all(&dir_ret_const);
    let _ = fs::remove_dir_all(&dir_ret_inc);
    let _ = fs::remove_dir_all(&dir_ok_const);
    let _ = fs::remove_dir_all(&dir_ok_all);
    let _ = fs::remove_dir_all(&dir_ok_clamp);
}

#[test]
fn rework_r2_p0_1_lean_float_convert_fail_closed() {
    let probe_src = r#"
pub fn probe() -> i32 {
    let y = f32(1.0e40f64);
    return 7i32;
}
pub #spec probe {
    no_trap
}
pub fn main() -> i64 { return 0; }
"#;
    let dir_probe = unique_temp_dir("r2_p0_1_lean_float_conv");
    let rep = prove_source(
        "r2_p0_1_lean_float_conv",
        probe_src,
        None,
        &opts_strict_lean(dir_probe.clone()),
    );
    let p = rep.proved.as_ref().expect("proved");
    assert_ne!(
        rep.verdict(),
        Some(ProveVerdict::Proved),
        "f64 -> f32 conversion `no_trap` MUST NOT be Proved under StrictLean! obligations={:?}",
        p.trust_ledger.obligations
    );
    assert!(
        p.exported_lean.is_empty(),
        "float Convert function MUST NOT be exported as a 0-trap Lean theorem: {:?}",
        p.exported_lean
    );
    let _ = fs::remove_dir_all(&dir_probe);
}

#[test]
fn rework_r2_p1_strict_lean_spec_existential_promotion() {
    let lean_available = resolve_lean_binary().is_some();
    if std::env::var_os("ZIL_REQUIRE_LEAN").is_some() {
        assert!(lean_available, "ZIL_REQUIRE_LEAN set but `lean` not found");
    }
    let expected_lean_ok = if lean_available {
        ProveVerdict::Proved
    } else {
        ProveVerdict::Incomplete
    };

    // 1. Exact Boss P1 `#spec` existential (`exists i: u8, i == 255`) -> Proved under StrictLean!
    let spec_255 = r#"
pub fn f() -> i32 { return 0i32; }
pub #spec f {
    ensures exists i: u8, i == 255
}
pub fn main() -> i64 { return 0; }
"#;
    let dir_255 = unique_temp_dir("r2_p1_spec_exists_255");
    let rep_255 = prove_source(
        "r2_p1_spec_exists_255",
        spec_255,
        None,
        &opts_strict_lean(dir_255.clone()),
    );
    let p_255 = rep_255.proved.as_ref().expect("proved");
    assert_eq!(
        p_255.policy_verdict(),
        expected_lean_ok,
        "StrictLean `#spec f {{ ensures exists i: u8, i == 255 }}` policy_verdict mismatch (lean_available={lean_available}): failures={:?}, obligations={:?}",
        p_255.trust_ledger.failures,
        p_255.trust_ledger.obligations
    );
    if lean_available {
        assert_eq!(
            rep_255.verdict(),
            Some(ProveVerdict::Proved),
            "expected overall verdict Proved under StrictLean with real Lean 4.37.1"
        );
        assert!(
            p_255
                .trust_ledger
                .lean_checked_theorems
                .iter()
                .any(|r| r.proof_object_checked),
            "expected proof_object_checked Lean theorem receipt"
        );
    } else {
        assert_ne!(
            rep_255.verdict(),
            Some(ProveVerdict::Proved),
            "StrictLean MUST NOT claim Proved when `lean` binary is absent"
        );
    }

    // 2. False `#spec` existential (`exists i: u8, i == 256`) -> REJECTED under StrictLean!
    let spec_256 = r#"
pub fn f() -> i32 { return 0i32; }
pub #spec f {
    ensures exists i: u8, i == 256
}
pub fn main() -> i64 { return 0; }
"#;
    let dir_256 = unique_temp_dir("r2_p1_spec_exists_256");
    let rep_256 = prove_source(
        "r2_p1_spec_exists_256",
        spec_256,
        None,
        &opts_strict_lean(dir_256.clone()),
    );
    let p_256 = rep_256.proved.as_ref().expect("proved");
    assert_eq!(
        rep_256.verdict(),
        Some(ProveVerdict::Failed),
        "StrictLean `#spec f {{ ensures exists i: u8, i == 256 }}` MUST be rejected!"
    );
    assert!(
        p_256.trust_ledger.lean_checked_theorems.is_empty(),
        "Lean 4 MUST NOT prove `exists i: u8, i == 256`"
    );

    let _ = fs::remove_dir_all(&dir_255);
    let _ = fs::remove_dir_all(&dir_256);
}

#[test]
fn rework_r3_p1_strict_lean_spec_calls_model_and_p0_1_float_helper() {
    let lean_available = resolve_lean_binary().is_some();
    if std::env::var_os("ZIL_REQUIRE_LEAN").is_some() {
        assert!(lean_available, "ZIL_REQUIRE_LEAN set but `lean` not found");
    }
    let expected_lean_ok = if lean_available {
        ProveVerdict::Proved
    } else {
        ProveVerdict::Incomplete
    };

    // 1. P1: `#spec` calling `pub #model fn foo(x: u8) -> u8 { x }` with 255 -> Proved under StrictLean!
    let model_255_src = r#"
pub #model fn foo(x: u8) -> u8 { x }
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures foo(255) == 255 }
pub fn main() -> i64 { return 0; }
"#;
    let dir_m255 = unique_temp_dir("r3_p1_lean_model_255");
    let rep_m255 = prove_source(
        "r3_p1_lean_model_255",
        model_255_src,
        None,
        &opts_strict_lean(dir_m255.clone()),
    );
    let p_m255 = rep_m255.proved.as_ref().expect("proved");
    assert_eq!(
        p_m255.policy_verdict(),
        expected_lean_ok,
        "StrictLean `#spec f {{ ensures foo(255) == 255 }}` policy_verdict mismatch (lean_available={lean_available}): failures={:?}, obs={:?}",
        p_m255.trust_ledger.failures,
        p_m255.trust_ledger.obligations
    );
    if lean_available {
        assert_eq!(rep_m255.verdict(), Some(ProveVerdict::Proved));
        assert!(
            p_m255
                .trust_ledger
                .lean_checked_theorems
                .iter()
                .any(|r| r.proof_object_checked),
            "expected proof_object_checked Lean receipt for foo(255)"
        );
    }

    // 2. P1: `#spec` calling `pub #model fn foo(x: u8) -> u8 { x }` with 256 -> REJECTED under StrictLean!
    let model_256_src = r#"
pub #model fn foo(x: u8) -> u8 { x }
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures foo(256) == 256 }
pub fn main() -> i64 { return 0; }
"#;
    let dir_m256 = unique_temp_dir("r3_p1_lean_model_256");
    let rep_m256 = prove_source(
        "r3_p1_lean_model_256",
        model_256_src,
        None,
        &opts_strict_lean(dir_m256.clone()),
    );
    let p_m256 = rep_m256.proved.as_ref().expect("proved");
    assert_ne!(
        p_m256.policy_verdict(),
        ProveVerdict::Proved,
        "StrictLean `#spec f {{ ensures foo(256) == 256 }}` MUST NOT be Proved!"
    );
    assert_eq!(
        rep_m256.verdict(),
        Some(ProveVerdict::Failed),
        "StrictLean `#spec f {{ ensures foo(256) == 256 }}` MUST fail!"
    );
    assert!(
        p_m256.trust_ledger.lean_checked_theorems.is_empty(),
        "Lean MUST NOT prove foo(256) == 256"
    );

    // 3. P1: Symbolic `u8` parameter calling `#model fn foo` -> Proved under StrictLean!
    let model_sym_src = r#"
pub #model fn foo(x: u8) -> u8 { x }
pub fn g(x: u8) -> u8 { return x; }
pub #spec g { ensures result == foo(x) }
pub fn main() -> i64 { return 0; }
"#;
    let dir_msym = unique_temp_dir("r3_p1_lean_model_sym");
    let rep_msym = prove_source(
        "r3_p1_lean_model_sym",
        model_sym_src,
        None,
        &opts_strict_lean(dir_msym.clone()),
    );
    let p_msym = rep_msym.proved.as_ref().expect("proved");
    assert_eq!(
        p_msym.policy_verdict(),
        expected_lean_ok,
        "StrictLean `g(x: u8)` with `ensures result == foo(x)` mismatch (lean_available={lean_available}): failures={:?}, obs={:?}",
        p_msym.trust_ledger.failures,
        p_msym.trust_ledger.obligations
    );
    if lean_available {
        assert_eq!(rep_msym.verdict(), Some(ProveVerdict::Proved));
        assert!(
            p_msym
                .trust_ledger
                .lean_checked_theorems
                .iter()
                .any(|r| r.proof_object_checked),
            "expected proof_object_checked Lean receipt for symbolic foo(x)"
        );
    }

    // 4. P0-1: `edgefloat-changed` (`ensures result == helper()`) under StrictLean -> NOT Proved!
    let edgefloat_src = r#"
pub fn helper() -> i32 {
    let y = f32(1.0e40f64);
    return 7i32;
}
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures result == helper() }
pub fn main() -> i64 { return 0; }
"#;
    let dir_ef = unique_temp_dir("r3_p0_1_lean_edgefloat");
    let rep_ef = prove_source(
        "r3_p0_1_lean_edgefloat",
        edgefloat_src,
        None,
        &opts_strict_lean(dir_ef.clone()),
    );
    let p_ef = rep_ef.proved.as_ref().expect("proved");
    assert_ne!(
        p_ef.policy_verdict(),
        ProveVerdict::Proved,
        "StrictLean `edgefloat-changed` MUST NOT be Proved! obs={:?}",
        p_ef.trust_ledger.obligations
    );
    assert_ne!(
        rep_ef.verdict(),
        Some(ProveVerdict::Proved),
        "StrictLean `edgefloat-changed` overall verdict MUST NOT be Proved!"
    );
    assert!(
        p_ef.trust_ledger.lean_checked_theorems.is_empty(),
        "Lean MUST NOT certify trapping program helper call `edgefloat-changed`"
    );

    let _ = fs::remove_dir_all(&dir_m255);
    let _ = fs::remove_dir_all(&dir_m256);
    let _ = fs::remove_dir_all(&dir_msym);
    let _ = fs::remove_dir_all(&dir_ef);
}

#[test]
fn rework_r4_p0_2_strict_lean_recursive_call_type_checking() {
    let lean_available = resolve_lean_binary().is_some();
    if std::env::var_os("ZIL_REQUIRE_LEAN").is_some() {
        assert!(lean_available, "ZIL_REQUIRE_LEAN set but `lean` not found");
    }
    let expected_lean_ok = if lean_available {
        ProveVerdict::Proved
    } else {
        ProveVerdict::Incomplete
    };

    // 1. StrictLean MUST reject ALL type-mismatched `#spec` / `#lemma` calls as `SpecError`
    //    (NEVER `Proved`, and 0 Lean receipts!), both WITH and WITHOUT `lean` on `PATH`!
    let strict_lean_spec_error_cases: &[(&str, &str)] = &[
        (
            "arr_len_2_to_3",
            r#"
pub fn k(a: [i32; 3]) -> i32 { return 7i32; }
pub fn f(a: [i32; 2]) -> i32 { return 7i32; }
pub #spec f { ensures k(a) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "arr_elem_i32_to_bool",
            r#"
pub fn k(a: [bool; 2]) -> i32 { return 7i32; }
pub fn f(a: [i32; 2]) -> i32 { return 7i32; }
pub #spec f { ensures k(a) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "struct_b_to_struct_a",
            r#"
pub struct A { pub x: i32 }
pub struct B { pub x: i32 }
pub fn k(a: A) -> i32 { return 7i32; }
pub fn f(b: B) -> i32 { return 7i32; }
pub #spec f { ensures k(b) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "lemma_seq_bool_to_seq_i32",
            r#"
pub #model fn k_seq(xs: Seq<i32>) -> i32 { 7 }
#lemma bad_seq(xs: Seq<bool>) {
    ensures k_seq(xs) == 7
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "spec_model_u8_to_i32_mismatch",
            r#"
pub #model fn id_i32(x: i32) -> i32 { x }
pub fn f(x: u8) -> u8 { return x; }
pub #spec f { ensures id_i32(x) == x }
pub fn main() -> i64 { return 0; }
"#,
        ),
    ];

    for (name, src) in strict_lean_spec_error_cases {
        let dir = unique_temp_dir(&format!("r4_p0_2_lean_err_{name}"));
        let rep = prove_source(
            &format!("r4_p0_2_lean_err_{name}"),
            src,
            None,
            &opts_strict_lean(dir.clone()),
        );
        let p = rep
            .proved
            .as_ref()
            .unwrap_or_else(|| panic!("{name} diags={:?}", rep.diagnostics));
        assert_eq!(
            p.policy_verdict(),
            ProveVerdict::SpecError,
            "StrictLean `{name}` MUST be SpecError (NEVER Proved)! obs={:?} failures={:?}",
            p.trust_ledger.obligations,
            p.trust_ledger.failures
        );
        assert!(
            p.trust_ledger.lean_checked_theorems.is_empty(),
            "Lean MUST NOT certify ill-typed `{name}`"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    // 2. Positive controls: exact matching types prove under StrictLean (with real Lean 4)!
    let strict_lean_ok_cases: &[(&str, &str)] = &[
        (
            "lemma_seq_i32_exact",
            r#"
pub #model fn k_seq(xs: Seq<i32>) -> i32 { 7 }
#lemma ok_seq(xs: Seq<i32>) {
    ensures k_seq(xs) == 7
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "spec_model_i32_exact",
            r#"
pub #model fn id_i32(x: i32) -> i32 { x }
pub fn f(x: i32) -> i32 { return x; }
pub #spec f { ensures result == id_i32(x) }
pub fn main() -> i64 { return 0; }
"#,
        ),
    ];

    for (name, src) in strict_lean_ok_cases {
        let dir = unique_temp_dir(&format!("r4_p0_2_lean_ok_{name}"));
        let rep = prove_source(
            &format!("r4_p0_2_lean_ok_{name}"),
            src,
            None,
            &opts_strict_lean(dir.clone()),
        );
        let p = rep
            .proved
            .as_ref()
            .unwrap_or_else(|| panic!("{name} diags={:?}", rep.diagnostics));
        assert_eq!(
            p.policy_verdict(),
            expected_lean_ok,
            "StrictLean positive `{name}` mismatch (lean_available={lean_available}): obs={:?} failures={:?}",
            p.trust_ledger.obligations,
            p.trust_ledger.failures
        );
        if lean_available {
            assert_eq!(rep.verdict(), Some(ProveVerdict::Proved));
            assert!(
                p.trust_ledger
                    .lean_checked_theorems
                    .iter()
                    .any(|r| r.proof_object_checked),
                "expected proof_object_checked Lean receipt for `{name}`"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }
}

// ============================================================================
// Boss 10-Domain Audit Stream 10D-C: P1-2, P1-3, P0-3 (Lean), and P0-4
// ============================================================================

#[test]
fn boss_10d_p1_2_inapplicable_proof_method_incomplete_never_refuted() {
    let opts = opts_strict_hybrid();

    // 1. Boss exact counterexample: `#lemma eq(x: u8) { ensures x <= 255 #proof { refl } }`
    //    Proposition is TRUE; `refl` simply cannot close it -> MUST be Incomplete (NEVER Refuted!).
    let refl_inapplicable = r#"
#lemma eq(x: u8) {
    ensures x <= 255
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_inc = prove_source("boss_10d_p1_2_refl_u8", refl_inapplicable, None, &opts);
    let p_inc = rep_inc.proved.as_ref().expect("proved");
    assert_eq!(
        p_inc.policy_verdict(),
        ProveVerdict::Incomplete,
        "inapplicable `#proof {{ refl }}` on true `x <= 255` MUST be Incomplete (NEVER Refuted!): failures={:?}, obs={:?}",
        p_inc.trust_ledger.failures,
        p_inc.trust_ledger.obligations
    );
    assert_eq!(
        rep_inc.verdict(),
        Some(ProveVerdict::Incomplete),
        "legacy verdict must also be Incomplete for ProofCheckRejected-only failure"
    );
    assert!(
        p_inc
            .trust_ledger
            .failures
            .iter()
            .all(|f| f.kind == FailureKind::ProofCheckRejected),
        "expected ProofCheckRejected failure kind: {:?}",
        p_inc.trust_ledger.failures
    );

    // 2. Same proposition with `#proof { smt }` -> Proved!
    let smt_proved = r#"
#lemma eq(x: u8) {
    ensures x <= 255
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_ok = prove_source("boss_10d_p1_2_smt_u8", smt_proved, None, &opts);
    let p_ok = rep_ok.proved.as_ref().expect("proved");
    assert_eq!(p_ok.policy_verdict(), ProveVerdict::Proved);
    assert_eq!(rep_ok.verdict(), Some(ProveVerdict::Proved));

    // 3. Genuine ground falsehood `#lemma bad() { ensures 1 == 2 #proof { refl } }` -> Refuted!
    let ground_false = r#"
#lemma bad() {
    ensures 1 == 2
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_bad = prove_source("boss_10d_p1_2_false_1_eq_2", ground_false, None, &opts);
    let p_bad = rep_bad.proved.as_ref().expect("proved");
    assert_eq!(
        p_bad.policy_verdict(),
        ProveVerdict::Refuted,
        "ground false `1 == 2` MUST be Refuted: {:?}",
        p_bad.trust_ledger.failures
    );
    assert_eq!(rep_bad.verdict(), Some(ProveVerdict::Failed));
}

#[test]
fn boss_10d_p1_3_lean_mutual_recursion_and_topological_scc_ordering() {
    let opts_hybrid = opts_strict_hybrid();
    let lean_available = resolve_lean_binary().is_some();
    if std::env::var_os("ZIL_REQUIRE_LEAN").is_some() {
        assert!(lean_available, "ZIL_REQUIRE_LEAN set but `lean` not found");
    }
    let expected_lean_ok = if lean_available {
        ProveVerdict::Proved
    } else {
        ProveVerdict::Incomplete
    };

    // 1. Boss exact minimal mutual-recursion counterexample (`even`/`odd` + `even(4) == true`).
    let mutual_src = r#"
#model fn even(n: u64) -> bool { if n == 0 { true } else { odd(n - 1) } }
#model fn odd(n: u64) -> bool { if n == 0 { false } else { even(n - 1) } }
#lemma eq() {
    ensures even(4) == true
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_h = prove_source("boss_10d_p1_3_mutual_h", mutual_src, None, &opts_hybrid);
    assert_eq!(
        rep_h.verdict(),
        Some(ProveVerdict::Proved),
        "mutual even/odd must prove under StrictHybrid: {:?}",
        rep_h.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );

    let dir_mut = unique_temp_dir("boss_10d_p1_3_mutual_l");
    let t0 = std::time::Instant::now();
    let rep_l = prove_source(
        "boss_10d_p1_3_mutual_l",
        mutual_src,
        None,
        &opts_strict_lean(dir_mut.clone()),
    );
    let elapsed = t0.elapsed();
    let p_l = rep_l.proved.as_ref().expect("proved");
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "StrictLean mutual even/odd must finish promptly (<10s), took {elapsed:?}"
    );
    assert_eq!(
        p_l.policy_verdict(),
        expected_lean_ok,
        "StrictLean mutual even(4) == true mismatch (lean_available={lean_available}): failures={:?}, obs={:?}",
        p_l.trust_ledger.failures,
        p_l.trust_ledger.obligations
    );
    assert!(
        p_l.trust_ledger
            .failures
            .iter()
            .all(|f| !f.reason.contains("Unknown identifier")),
        "must never emit broken Lean with Unknown identifier: {:?}",
        p_l.trust_ledger.failures
    );

    // 2. Out-of-order non-recursive models (`caller` declared BEFORE `callee`) must be
    //    topologically ordered so StrictLean compiles cleanly and proves!
    let ooo_src = r#"
#model fn caller(x: i32) -> i32 { callee(x) }
#model fn callee(x: i32) -> i32 { if x < 1000 { x + 1 } else { 1000 } }
#lemma eq() {
    ensures caller(4) == 5
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    let dir_ooo = unique_temp_dir("boss_10d_p1_3_ooo_l");
    let rep_ooo = prove_source(
        "boss_10d_p1_3_ooo_l",
        ooo_src,
        None,
        &opts_strict_lean(dir_ooo.clone()),
    );
    let p_ooo = rep_ooo.proved.as_ref().expect("proved");
    assert_eq!(
        p_ooo.policy_verdict(),
        expected_lean_ok,
        "StrictLean out-of-order models mismatch (lean_available={lean_available}): failures={:?}, obs={:?}",
        p_ooo.trust_ledger.failures,
        p_ooo.trust_ledger.obligations
    );

    // 3. Symbolic false claim on mutually recursive model must fail quickly (NEVER hang!).
    let sym_false_src = r#"
#model fn even(n: u64) -> bool { if n == 0 { true } else { odd(n - 1) } }
#model fn odd(n: u64) -> bool { if n == 0 { false } else { even(n - 1) } }
#lemma bad_sym(n: u64) {
    ensures even(n) == true
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#;
    let dir_sym = unique_temp_dir("boss_10d_p1_3_sym_false_l");
    let t_sym = std::time::Instant::now();
    let rep_sym = prove_source(
        "boss_10d_p1_3_sym_false_l",
        sym_false_src,
        None,
        &opts_strict_lean(dir_sym.clone()),
    );
    assert!(
        t_sym.elapsed() < std::time::Duration::from_secs(10),
        "symbolic mutual recursion must NOT hang Lean, took {:?}",
        t_sym.elapsed()
    );
    let p_sym = rep_sym.proved.as_ref().expect("proved");
    assert_ne!(
        p_sym.policy_verdict(),
        ProveVerdict::Proved,
        "false symbolic `even(n) == true` MUST NOT be Proved!"
    );

    let _ = fs::remove_dir_all(&dir_mut);
    let _ = fs::remove_dir_all(&dir_ooo);
    let _ = fs::remove_dir_all(&dir_sym);
}

#[test]
fn boss_10d_p0_3_strict_lean_spec_ghost_let_and_ghost_var_validation() {
    let lean_available = resolve_lean_binary().is_some();
    if std::env::var_os("ZIL_REQUIRE_LEAN").is_some() {
        assert!(lean_available, "ZIL_REQUIRE_LEAN set but `lean` not found");
    }
    let expected_lean_ok = if lean_available {
        ProveVerdict::Proved
    } else {
        ProveVerdict::Incomplete
    };

    // 1. All 5 Boss counterexamples MUST fail with SpecError under StrictLean (NEVER Proved, 0 Lean receipts)!
    let bad_cases: &[(&str, &str)] = &[
        (
            "let_missing",
            r#"
pub fn f(x: i32) -> i32 { return x; }
pub #spec f {
    let t = missing
    ensures result == x
}
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "let_div0",
            r#"
pub fn f(x: i32) -> i32 { return x; }
pub #spec f {
    let t = 1 / 0
    ensures result == x
}
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "let_type_err",
            r#"
pub fn f(x: i32) -> i32 { return x; }
pub #spec f {
    let t = 1 + true
    ensures result == x
}
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "ghost_let_missing",
            r#"
pub fn f(x: i32) -> i32 { return x; }
pub #spec f {
    ghost let t = missing
    ensures result == x
}
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "ghost_var_missing",
            r#"
pub fn f(x: i32) -> i32 { return x; }
pub #spec f {
    ghost var t = missing
    ensures result == x
}
pub fn main() -> i64 { return 0; }
"#,
        ),
    ];

    for (name, src) in bad_cases {
        let dir = unique_temp_dir(&format!("boss_10d_p0_3_bad_{name}"));
        let rep = prove_source(
            &format!("boss_10d_p0_3_bad_{name}"),
            src,
            None,
            &opts_strict_lean(dir.clone()),
        );
        let p = rep
            .proved
            .as_ref()
            .unwrap_or_else(|| panic!("{name} diags={:?}", rep.diagnostics));
        assert_eq!(
            p.policy_verdict(),
            ProveVerdict::SpecError,
            "StrictLean `{name}` MUST classify as SpecError (NEVER Proved!): failures={:?}, obs={:?}",
            p.trust_ledger.failures,
            p.trust_ledger.obligations
        );
        assert!(
            p.trust_ledger.lean_checked_theorems.is_empty(),
            "StrictLean `{name}` MUST NOT produce any Lean theorem receipts"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    // 2a. Valid `#spec` with `let t = x` and `ensures result == x` -> Proved under StrictLean!
    let valid_let_unused_src = r#"
pub fn f(x: i32) -> i32 { return x; }
pub #spec f {
    let t = x
    ensures result == x
}
pub fn main() -> i64 { return 0; }
"#;
    let dir_ok0 = unique_temp_dir("boss_10d_p0_3_valid_let_unused");
    let rep_ok0 = prove_source(
        "boss_10d_p0_3_valid_let_unused",
        valid_let_unused_src,
        None,
        &opts_strict_lean(dir_ok0.clone()),
    );
    let p_ok0 = rep_ok0.proved.as_ref().expect("proved");
    assert_eq!(
        p_ok0.policy_verdict(),
        expected_lean_ok,
        "StrictLean valid `let t = x; ensures result == x` mismatch (lean_available={lean_available}): failures={:?}, obs={:?}",
        p_ok0.trust_ledger.failures,
        p_ok0.trust_ledger.obligations
    );
    if lean_available {
        assert_eq!(rep_ok0.verdict(), Some(ProveVerdict::Proved));
    }

    // 2b. Valid `#spec` with `let t = x` and `ensures result == t`:
    //     Lean exporter MUST cleanly validate `t = x`, substitute `t := x` into `ensures`,
    //     produce zero `lean-export` errors, and discharge the exported theorem with real Lean 4.37.1!
    let valid_let_src = r#"
pub fn f(x: i32) -> i32 { return x; }
pub #spec f {
    let t = x
    ensures result == t
}
pub fn main() -> i64 { return 0; }
"#;
    let dir_ok = unique_temp_dir("boss_10d_p0_3_valid_let");
    let rep_ok = prove_source(
        "boss_10d_p0_3_valid_let",
        valid_let_src,
        None,
        &opts_strict_lean(dir_ok.clone()),
    );
    let p_ok = rep_ok.proved.as_ref().expect("proved");
    assert!(
        p_ok.trust_ledger
            .failures
            .iter()
            .all(|f| f.phase != "lean-export" && f.phase != "lean4-comparator"),
        "valid `let t = x; ensures result == t` must have zero Lean errors: {:?}",
        p_ok.trust_ledger.failures
    );
    assert!(
        p_ok.exported_lean
            .iter()
            .any(|t| t.root_obligation.ends_with("ensures_0") && t.lean_source.contains("(x = x)")),
        "expected Lean theorem with `t` substituted to `x`: {:?}",
        p_ok.exported_lean
            .iter()
            .map(|t| (&t.root_obligation, &t.lean_source))
            .collect::<Vec<_>>()
    );
    if lean_available {
        assert!(
            p_ok.trust_ledger
                .lean_checked_theorems
                .iter()
                .any(|r| r.proof_object_checked),
            "expected proof_object_checked Lean receipt for valid `let t = x; ensures result == t`: obs={:?}",
            p_ok.trust_ledger.obligations
        );
        if p_ok.trust_ledger.failures.is_empty() {
            assert_eq!(p_ok.policy_verdict(), ProveVerdict::Proved);
        }
    }
    let _ = fs::remove_dir_all(&dir_ok0);
    let _ = fs::remove_dir_all(&dir_ok);
}

#[test]
fn boss_10d_p0_4_model_legality_obligations_hybrid_and_strict_lean() {
    let opts_hybrid = opts_strict_hybrid();
    let lean_available = resolve_lean_binary().is_some();
    if std::env::var_os("ZIL_REQUIRE_LEAN").is_some() {
        assert!(lean_available, "ZIL_REQUIRE_LEAN set but `lean` not found");
    }

    // 1. Standalone valid `pub #model fn id_u8(x: u8) -> u8 { x }` (no lemmas/specs!):
    //    - StrictHybrid: emits `model::id_u8` as ProvedKernel + kernel_checked_lemmas -> Proved!
    //    - StrictLean: promotes `model::id_u8` to ProvedLeanExternal -> Proved (when lean available) / Incomplete (when absent)!
    let standalone_model = r#"
pub #model fn id_u8(x: u8) -> u8 { x }
pub fn main() -> i64 { return 0; }
"#;
    let rep_h = prove_source(
        "boss_10d_p0_4_standalone_h",
        standalone_model,
        None,
        &opts_hybrid,
    );
    let p_h = rep_h.proved.as_ref().expect("proved");
    assert_eq!(p_h.policy_verdict(), ProveVerdict::Proved);
    assert!(
        p_h.trust_ledger
            .obligations
            .iter()
            .any(|o| o.name == "model::id_u8" && o.status == ObligationStatus::ProvedKernel),
        "expected ProvedKernel `model::id_u8` in StrictHybrid: {:?}",
        p_h.trust_ledger.obligations
    );
    assert!(
        p_h.trust_ledger
            .kernel_checked_lemmas
            .iter()
            .any(|r| { r.obligation == "model::id_u8" && r.engine == "zil-kernel-model-legality" }),
        "expected ProofRecord for `model::id_u8`: {:?}",
        p_h.trust_ledger.kernel_checked_lemmas
    );

    let dir_l = unique_temp_dir("boss_10d_p0_4_standalone_l");
    let rep_l = prove_source(
        "boss_10d_p0_4_standalone_l",
        standalone_model,
        None,
        &opts_strict_lean(dir_l.clone()),
    );
    let p_l = rep_l.proved.as_ref().expect("proved");
    if lean_available {
        assert_eq!(
            p_l.policy_verdict(),
            ProveVerdict::Proved,
            "standalone valid `#model` must prove under StrictLean: failures={:?}, obs={:?}",
            p_l.trust_ledger.failures,
            p_l.trust_ledger.obligations
        );
        assert!(
            p_l.trust_ledger.obligations.iter().any(|o| {
                o.name == "model::id_u8" && o.status == ObligationStatus::ProvedLeanExternal
            }),
            "expected `model::id_u8` promoted to ProvedLeanExternal: {:?}",
            p_l.trust_ledger.obligations
        );
    } else {
        assert_eq!(p_l.policy_verdict(), ProveVerdict::Incomplete);
    }

    // 2. Illegal `#model` MUST record `model::bad_u8` as Failed with SpecOrInputError -> SpecError!
    let bad_model = r#"
pub #model fn bad_u8(x: u8) -> u8 { 256 }
pub fn main() -> i64 { return 0; }
"#;
    let rep_bad = prove_source("boss_10d_p0_4_bad_model", bad_model, None, &opts_hybrid);
    let p_bad = rep_bad.proved.as_ref().expect("proved");
    assert_eq!(p_bad.policy_verdict(), ProveVerdict::SpecError);
    assert!(
        p_bad
            .trust_ledger
            .obligations
            .iter()
            .any(|o| o.name == "model::bad_u8" && o.status == ObligationStatus::Failed),
        "expected Failed `model::bad_u8`: {:?}",
        p_bad.trust_ledger.obligations
    );

    let _ = fs::remove_dir_all(&dir_l);
}
