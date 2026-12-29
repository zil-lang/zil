#![cfg(feature = "formal")]

//! Track F Wave F-B1 (F2/F3/F4) comprehensive soundness & scaling tests:
//! - Item 05: IEEE floating-point soundness (NaN refutation, +0.0 vs -0.0, finite/non-NaN guards)
//! - Item 06: Non-local destinations (wrapping, bitwise fresh havoc, checked ops, `Rvalue::Convert`)
//! - Item 07: Risky-op splitting (`i32::MAX + 1` unreachable exit vs `no_trap`, `Assert`/array bounds,
//!   explicit `Trap`, callee `no_trap` propagation)
//! - Item 09: Distinct scope params aliasing (`@a` vs `@b`), `Cell`/interior mutability, nested fields
//! - Item 10: Closed-host `stable O` intermediate-yield detection (`1 -> 9 -> yield -> 1`),
//!   unrelated-field preservation, and Tarjan mutual-induction SCC invalidation
//! - Item 11: `defer` return-value ordering, cleanup trap isolation, and external total-return
//!   multi-block consistency
//! - Item 13: Passive SSA DAG-merged branch scaling for `n = 7, 16, 32, 64` under `cvc5 --strict`
//! - Item 16: `stable xs[0]` self yield-pre `D(O, s)`, peer `truncate(0)`, post-resume truncate,
//!   and `stable missing[0]` binding error
//! - F4: Transparent pure helper unfolding & retired AST `unsafe_drop` / `#proof` negative controls

use std::time::Instant;
use zil_driver::{
    FailureKind, ObligationStatus, ProveCliOptions, ProveOptions, ProveVerdict, SmtSolver,
    prove_source,
};

fn opts_z3() -> ProveCliOptions {
    ProveCliOptions {
        prove: ProveOptions {
            solver: SmtSolver::Z3,
            strict: false,
            ..ProveOptions::default()
        },
        ..ProveCliOptions::default()
    }
}

fn opts_cvc5_strict() -> ProveCliOptions {
    ProveCliOptions {
        prove: ProveOptions {
            solver: SmtSolver::Cvc5,
            strict: true,
            ..ProveOptions::default()
        },
        ..ProveCliOptions::default()
    }
}

fn opts_cvc5() -> ProveCliOptions {
    ProveCliOptions {
        prove: ProveOptions {
            solver: SmtSolver::Cvc5,
            strict: false,
            ..ProveOptions::default()
        },
        ..ProveCliOptions::default()
    }
}

// ============================================================================
// Item 05: IEEE Floating-Point Soundness (NaN, +0.0 vs -0.0)
// ============================================================================

#[test]
fn item05_float_soundness_nan_and_signed_zero() {
    let src = r#"
pub fn f_id(x: f64) -> f64 {
    return x;
}
pub fn f_recip_eq32(x: f32, y: f32) -> bool {
    let one: f32 = 1.0f32;
    return (one / x) == (one / y);
}
pub fn f_recip_eq64(x: f64, y: f64) -> bool {
    return (1.0 / x) == (1.0 / y);
}
pub fn main() -> i64 { return 0; }
"#;

    // 1. Unconditional `ensures result == x` on f64 MUST FAIL because NaN != NaN!
    let rep_nan = prove_source(
        "item05_f64_id_nan_fails",
        src,
        Some("#spec f_id { ensures result == x }"),
        &opts_z3(),
    );
    let p_nan = rep_nan
        .proved
        .as_ref()
        .unwrap_or_else(|| panic!("diags={:?}", rep_nan.diagnostics));
    assert_eq!(
        rep_nan.verdict(),
        Some(ProveVerdict::Failed),
        "unconditional f64 `ensures result == x` MUST fail due to NaN! obligations={:?}",
        p_nan.trust_ledger.obligations
    );

    // 2. Excluding NaN (`requires x == x`) proves in SMT (z3) and is Incomplete/Proved under strict cvc5 (NEVER Failed!).
    let rep_non_nan_z3 = prove_source(
        "item05_f64_id_non_nan_z3",
        src,
        Some("#spec f_id { requires x == x\n ensures result == x }"),
        &opts_z3(),
    );
    let p_z3 = rep_non_nan_z3
        .proved
        .as_ref()
        .unwrap_or_else(|| panic!("diags={:?}", rep_non_nan_z3.diagnostics));
    assert_eq!(
        rep_non_nan_z3.verdict(),
        Some(ProveVerdict::Proved),
        "f64 identity with `requires x == x` must prove in SMT! failures={:?}, obs={:?}",
        p_z3.trust_ledger.failures,
        p_z3.trust_ledger.obligations
    );

    let rep_non_nan_strict = prove_source(
        "item05_f64_id_non_nan_strict",
        src,
        Some("#spec f_id { requires x == x\n ensures result == x }"),
        &opts_cvc5_strict(),
    );
    assert!(
        matches!(
            rep_non_nan_strict.verdict(),
            Some(ProveVerdict::Proved | ProveVerdict::Incomplete)
        ),
        "strict cvc5 on valid non-NaN f64 must be Proved or explicit Incomplete (not Failed): got {:?}",
        rep_non_nan_strict.verdict()
    );

    // 3a. `+0.0 == -0.0` MUST NOT conflate `1.0f32 / +0.0` (+inf) with `1.0f32 / -0.0` (-inf)!
    let rep_sz32 = prove_source(
        "item05_signed_zero_recip_f32_fails",
        src,
        Some("#spec f_recip_eq32 { requires x == y\n ensures result == true }"),
        &opts_cvc5(),
    );
    assert_eq!(
        rep_sz32.verdict(),
        Some(ProveVerdict::Failed),
        "`requires x == y` on f32 MUST refute `1.0 / x == 1.0 / y` (+0.0 vs -0.0)!"
    );

    // 3b. On f64, `1.0 / x == 1.0 / y` MUST NEVER prove (Failed or explicit Incomplete on solver timeout).
    let rep_sz64 = prove_source(
        "item05_signed_zero_recip_f64_not_proved",
        src,
        Some("#spec f_recip_eq64 { requires x == y\n ensures result == true }"),
        &opts_cvc5(),
    );
    assert!(
        matches!(
            rep_sz64.verdict(),
            Some(ProveVerdict::Failed | ProveVerdict::Incomplete)
        ),
        "`requires x == y` on f64 MUST NEVER prove `1.0 / x == 1.0 / y` (+0.0 vs -0.0): got {:?}",
        rep_sz64.verdict()
    );
}

// ============================================================================
// Item 06: Non-Local Destinations (Wrapping, Bitwise, Checked Arith, Convert)
// ============================================================================

#[test]
fn item06_non_local_dest_wrapping_bitwise_checked_and_convert() {
    let src = r#"
pub struct Box8 { pub v: i8, }
pub struct Box64 { pub v: i64, }

pub fn wrap_field(b: Box8~) -> i8 {
    b.v = b.v +% 1i8;
    return b.v;
}

pub fn bit_field(b: Box64~, a: i64, c: i64) -> i64 {
    b.v = a & c;
    return b.v;
}

pub fn checked_field_add(b: Box64~) -> i64 {
    b.v = b.v + 1;
    return b.v;
}

pub fn narrow_cast(x: i64) -> i32 {
    return x :> i32;
}

pub fn main() -> i64 { return 0; }
"#;

    // 1. Wrapping add on field destination wraps cleanly at i8::MAX -> -128 (NOT unbounded 128!).
    let rep_wrap_ok = prove_source(
        "item06_wrap_field_ok",
        src,
        Some("#spec wrap_field { requires old(b.v) == 127\n ensures result == -128 }"),
        &opts_cvc5_strict(),
    );
    assert_eq!(
        rep_wrap_ok.verdict(),
        Some(ProveVerdict::Proved),
        "wrapping add on field destination must wrap 127 +% 1 to -128! failures={:?}",
        rep_wrap_ok
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.failures)
    );

    let rep_wrap_bad = prove_source(
        "item06_wrap_field_not_128",
        src,
        Some("#spec wrap_field { requires old(b.v) == 127\n ensures result == 128 }"),
        &opts_z3(),
    );
    assert_eq!(
        rep_wrap_bad.verdict(),
        Some(ProveVerdict::Failed),
        "wrapping add on i8 field MUST NOT degrade to unbounded Int (128)!"
    );

    // 2. Bitwise op on field destination MUST NOT fabricate literal 0!
    let rep_bit_bad = prove_source(
        "item06_bitwise_field_not_zero",
        src,
        Some("#spec bit_field { ensures result == 0 }"),
        &opts_z3(),
    );
    assert_eq!(
        rep_bit_bad.verdict(),
        Some(ProveVerdict::Failed),
        "bitwise `&` on field destination must havoc to fresh symbol, NEVER literal 0!"
    );

    // 3. Checked integer add on field destination MUST still fail `no_trap`!
    let rep_chk_fail = prove_source(
        "item06_checked_field_no_trap_fails",
        src,
        Some("#spec checked_field_add { no_trap }"),
        &opts_cvc5_strict(),
    );
    assert_eq!(
        rep_chk_fail.verdict(),
        Some(ProveVerdict::Failed),
        "checked `+` on field destination MUST fail `no_trap` at i64::MAX!"
    );

    // 4. `Rvalue::Convert` narrowing i64 -> i32 MUST fail `no_trap` when unbounded, pass when bounded!
    let rep_conv_fail = prove_source(
        "item06_convert_unbounded_fails",
        src,
        Some("#spec narrow_cast { no_trap }"),
        &opts_cvc5_strict(),
    );
    assert_eq!(
        rep_conv_fail.verdict(),
        Some(ProveVerdict::Failed),
        "unbounded `i64 as i32` convert MUST fail `no_trap`!"
    );

    let rep_conv_ok = prove_source(
        "item06_convert_bounded_ok",
        src,
        Some("#spec narrow_cast { requires x >= -2147483648 && x <= 2147483647\n no_trap }"),
        &opts_cvc5_strict(),
    );
    assert_eq!(
        rep_conv_ok.verdict(),
        Some(ProveVerdict::Proved),
        "in-range `i64 as i32` convert must prove `no_trap`! failures={:?}",
        rep_conv_ok
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.failures)
    );
}

// ============================================================================
// Item 07: Risky-Op Splitting, Array Bounds `Assert`, `Trap`, & Callee `no_trap`
// ============================================================================

#[test]
fn item07_risky_op_splitting_assert_trap_and_callee_no_trap() {
    let src = r#"
pub fn always_overflow() -> i32 {
    let m: i32 = 2147483647i32;
    return m + 1i32;
}

pub fn array_oob() -> i64 {
    let a: [i64; 2] = [10, 20];
    let idx: usize = 2;
    return a[idx];
}

pub fn array_in_bounds() -> i64 {
    let a: [i64; 2] = [10, 20];
    let idx: usize = 1;
    return a[idx];
}

pub fn trap_callee(x: i32) -> i32 {
    return x + 1i32;
}

pub fn calls_trapping(x: i32) -> i32 {
    return trap_callee(x);
}

pub fn explicit_div_zero(x: i64) -> i64 {
    return x / 0;
}

pub fn main() -> i64 { return 0; }
"#;

    // 1. `i32::MAX + 1` WITHOUT `no_trap`: normal exit is unreachable (`R ∧ G` unsat), so
    //    `ensures result <= 2147483647` MUST NOT fabricate `2147483648` as an i32 counterexample!
    let rep_no_ce = prove_source(
        "item07_overflow_unreachable_exit_no_fake_ce",
        src,
        Some("#spec always_overflow { ensures result <= 2147483647 }"),
        &opts_cvc5_strict(),
    );
    assert_eq!(
        rep_no_ce.verdict(),
        Some(ProveVerdict::Proved),
        "i32::MAX + 1 without no_trap has unreachable normal exit; MUST NOT fabricate 2147483648 counterexample! failures={:?}",
        rep_no_ce.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );

    // 2. Adding `no_trap` to `always_overflow` MUST FAIL because failure edge `R ∧ ¬G` is reachable!
    let rep_overflow_nt = prove_source(
        "item07_overflow_with_no_trap_fails",
        src,
        Some("#spec always_overflow { no_trap\n ensures result <= 2147483647 }"),
        &opts_cvc5_strict(),
    );
    assert_eq!(
        rep_overflow_nt.verdict(),
        Some(ProveVerdict::Failed),
        "i32::MAX + 1 WITH `no_trap` MUST FAIL!"
    );

    // 3. Array length 2: index 2 MUST FAIL `no_trap`, index 1 MUST PASS `no_trap`!
    let rep_oob = prove_source(
        "item07_array_oob_fails_no_trap",
        src,
        Some("#spec array_oob { no_trap }"),
        &opts_cvc5_strict(),
    );
    assert_eq!(
        rep_oob.verdict(),
        Some(ProveVerdict::Failed),
        "array[2] on length-2 array MUST FAIL `no_trap`!"
    );

    let rep_inb = prove_source(
        "item07_array_in_bounds_passes_no_trap",
        src,
        Some("#spec array_in_bounds { no_trap }"),
        &opts_cvc5_strict(),
    );
    assert_eq!(
        rep_inb.verdict(),
        Some(ProveVerdict::Proved),
        "array[1] on length-2 array must PASS `no_trap`! failures={:?}",
        rep_inb.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );

    // 4. Calling a trapping callee MUST FAIL caller's `no_trap`!
    let rep_callee = prove_source(
        "item07_callee_no_trap_propagation_fails",
        src,
        Some("#spec calls_trapping { no_trap }"),
        &opts_cvc5_strict(),
    );
    assert_eq!(
        rep_callee.verdict(),
        Some(ProveVerdict::Failed),
        "calling trapping callee `trap_callee(x)` MUST FAIL caller's `no_trap`!"
    );

    // 5. Explicit div-by-zero trap MUST FAIL `no_trap`!
    let rep_div0 = prove_source(
        "item07_div_zero_fails_no_trap",
        src,
        Some("#spec explicit_div_zero { no_trap }"),
        &opts_cvc5_strict(),
    );
    assert_eq!(
        rep_div0.verdict(),
        Some(ProveVerdict::Failed),
        "reachable division by zero MUST FAIL `no_trap`!"
    );
}

// ============================================================================
// Item 09: Distinct Scope Params Aliasing, `Cell` Interior Mutability, Nested Fields
// ============================================================================

#[test]
fn item09_scope_aliasing_cell_interior_mutability_and_nested_fields() {
    let src = r#"
pub struct S { pub v: i64, }
pub struct Inner { pub x: i64, pub y: i64, }
pub struct Outer { pub inner: Inner, pub z: i64, }

pub fn write_two_regions<@a, @b>(x: S@a, y: S@b) -> i64 {
    x.v = 7;
    return x.v;
}

pub fn cell_local_exact() -> i64 {
    let c = Cell.new(1i64);
    c.set(7);
    return c.get();
}

pub fn cell_two_handles(c1: Cell<i64>^, c2: Cell<i64>^) -> i64 {
    let before = c2.get();
    c1.set(7);
    return c2.get() -% before;
}

pub fn nested_field_write(o: Outer~) -> i64 {
    o.inner.x = 99;
    return o.inner.x;
}

pub fn main() -> i64 { return 0; }
"#;

    // 1a. Distinct scope params `@a, @b`: writing `x.v = 7` MUST havoc `y.v` (cannot prove `y.v == old(y.v)`)!
    let rep_alias_fail = prove_source(
        "item09_distinct_regions_may_alias",
        src,
        Some("#spec write_two_regions { ensures y.v == old(y.v) }"),
        &opts_z3(),
    );
    assert_eq!(
        rep_alias_fail.verdict(),
        Some(ProveVerdict::Failed),
        "fn f<@a, @b>(x: S@a, y: S@b) may alias the same object: writing x.v MUST refute `y.v == old(y.v)`!"
    );

    // 1b. Same-object write-then-read stays exact (`x.v == 7 && result == 7`)!
    let rep_same_ok = prove_source(
        "item09_same_object_exact_readback",
        src,
        Some("#spec write_two_regions { ensures result == 7 && x.v == 7 }"),
        &opts_cvc5_strict(),
    );
    assert_eq!(
        rep_same_ok.verdict(),
        Some(ProveVerdict::Proved),
        "writing x.v = 7 then reading back x.v must prove exact value 7! failures={:?}",
        rep_same_ok
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.failures)
    );

    // 2a. `Cell` write 7 with no interference reads back 7!
    let rep_cell_ok = prove_source(
        "item09_cell_exact_readback",
        src,
        Some("#spec cell_local_exact { ensures result == 7 }"),
        &opts_cvc5_strict(),
    );
    assert_eq!(
        rep_cell_ok.verdict(),
        Some(ProveVerdict::Proved),
        "Cell.new(1); c.set(7); c.get() must prove result == 7! failures={:?}",
        rep_cell_ok
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.failures)
    );

    // 2b. Two `Cell<i64>^` handles may alias: writing `c1.set(7)` MUST refute `c2.get() == before`!
    let rep_cell_alias = prove_source(
        "item09_cell_two_handles_may_alias",
        src,
        Some("#spec cell_two_handles { ensures result == 0 }"),
        &opts_z3(),
    );
    assert_eq!(
        rep_cell_alias.verdict(),
        Some(ProveVerdict::Failed),
        "two Cell<i64>^ handles may alias: writing c1.set(7) MUST refute c2 unchanged!"
    );

    // 2c. `classify_function` MUST mark `cell_two_handles` (which performs `CellSet`) as `!has_value`!
    let p_cell = rep_cell_alias.proved.as_ref().unwrap();
    let prof = p_cell
        .profiles
        .iter()
        .find(|p| p.name.ends_with("cell_two_handles"))
        .expect("cell_two_handles profile must exist");
    assert!(
        !prof.has_value,
        "function writing through `Cell.set` MUST NOT be classified as pure `Value`: {prof:?}"
    );

    // 3. Multi-level nested field write `o.inner.x = 99` preserves sibling `o.inner.y` and `old(o.inner.x)`!
    let rep_nested_ok = prove_source(
        "item09_nested_field_preserves_sibling",
        src,
        Some(
            "#spec nested_field_write { ensures o.inner.x == 99 && o.inner.y == old(o.inner.y) && o.z == old(o.z) }",
        ),
        &opts_cvc5_strict(),
    );
    assert_eq!(
        rep_nested_ok.verdict(),
        Some(ProveVerdict::Proved),
        "nested field write `o.inner.x = 99` must preserve `o.inner.y` and `o.z`! failures={:?}",
        rep_nested_ok
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.failures)
    );

    let rep_nested_bad = prove_source(
        "item09_nested_field_changes_old",
        src,
        Some("#spec nested_field_write { ensures o.inner.x == old(o.inner.x) }"),
        &opts_z3(),
    );
    assert_eq!(
        rep_nested_bad.verdict(),
        Some(ProveVerdict::Failed),
        "nested field write `o.inner.x = 99` MUST refute `o.inner.x == old(o.inner.x)`!"
    );
}

// ============================================================================
// Item 10: Closed-Host `stable O` Intermediate Yield & Tarjan Mutual-Induction SCC
// ============================================================================

#[test]
fn item10_stable_intermediate_yield_and_mutual_induction_scc() {
    // 1. Task A does `s.v = 9; yield_now(); s.v = 1;` (start==end if s.v started 1),
    //    while Task B has `stable s.v`: MUST FAIL because intermediate `9` is observable at yield!
    let src_intermediate_dirty = r#"
pub struct Shared { pub v: i64, pub other: i64, }

pub fn task_a<@w>(s: Shared@w) {
    s.v = 9;
    yield_now();
    s.v = 1;
}

pub fn task_b<@w>(s: Shared@w) -> i64 {
    let first = s.v;
    yield_now();
    return s.v -% first;
}

pub fn run_host() -> i64 {
    w: {
        let s = Shared { v: 1, other: 0 }@w;
        serial @w {
            let t1 = go { task_a(s); };
            let t2 = go { let _ = task_b(s); };
            t1.wait();
            t2.wait();
        }
    }
    return 0;
}
pub fn main() -> i64 { return run_host(); }
"#;
    let rep_dirty = prove_source(
        "item10_intermediate_yield_mutation_fails",
        src_intermediate_dirty,
        Some("#spec task_b { stable s.v\n ensures result == 0 }"),
        &opts_z3(),
    );
    assert_eq!(
        rep_dirty.verdict(),
        Some(ProveVerdict::Failed),
        "Task A `1 -> 9; yield_now(); 9 -> 1` MUST FAIL Task B's `stable s.v` at intermediate yield boundary!"
    );

    // 2. Task A writes ONLY unrelated field `s.other = 9; yield_now();`: Task B's `stable s.v` PROVES
    //    with policy_verdict == Proved (zero open stability_assumptions)!
    let src_unrelated = r#"
pub struct Shared { pub v: i64, pub other: i64, }

pub fn task_a<@w>(s: Shared@w) {
    s.other = 9;
    yield_now();
    s.other = 2;
}

pub fn task_b<@w>(s: Shared@w) -> i64 {
    let first = s.v;
    yield_now();
    return s.v -% first;
}

pub fn run_host() -> i64 {
    w: {
        let s = Shared { v: 1, other: 0 }@w;
        serial @w {
            let t1 = go { task_a(s); };
            let t2 = go { let _ = task_b(s); };
            t1.wait();
            t2.wait();
        }
    }
    return 0;
}
pub fn main() -> i64 { return run_host(); }
"#;
    let rep_unrel = prove_source(
        "item10_unrelated_field_write_proves_closed_host",
        src_unrelated,
        Some("#spec task_b { stable s.v\n ensures result == 0 }"),
        &opts_cvc5_strict(),
    );
    let p_unrel = rep_unrel
        .proved
        .as_ref()
        .unwrap_or_else(|| panic!("diags={:?}", rep_unrel.diagnostics));
    assert_eq!(
        p_unrel.policy_verdict(),
        ProveVerdict::Proved,
        "unrelated field write in closed host must completely discharge `stable s.v` to Proved! failures={:?}, assumptions={:?}",
        p_unrel.trust_ledger.failures,
        p_unrel.trust_ledger.stability_assumptions
    );

    // 3. Mutual-induction SCC:
    //    - `task_a` preserves `p.b` assuming `p.a == 1`; `task_b` preserves `p.a` assuming `p.b == 1`.
    //    - `task_c` has independent `stable ind.val`.
    //    - Clean version: ALL prove jointly!
    //    - Callback-breaking version: `task_a` invokes opaque callback `cb(p)` -> invalidates BOTH
    //      `p.a` AND `p.b` in the mutual SCC while keeping independent `ind.val` PROVED!
    let src_scc_clean = r#"
pub struct Pair { pub a: i64, pub b: i64, }
pub struct Indep { pub val: i64, }

pub fn task_a<@w>(p: Pair@w) -> i64 {
    if p.a != 1 {
        p.b = 9;
    }
    yield_now();
    return p.a;
}

pub fn task_b<@w>(p: Pair@w) -> i64 {
    if p.b != 1 {
        p.a = 9;
    }
    yield_now();
    return p.b;
}

pub fn task_c<@w>(ind: Indep@w) -> i64 {
    let before = ind.val;
    yield_now();
    return ind.val -% before;
}

pub fn run_host() -> i64 {
    w: {
        let p = Pair { a: 1, b: 1 }@w;
        let ind = Indep { val: 42 }@w;
        serial @w {
            let t1 = go { let _ = task_a(p); };
            let t2 = go { let _ = task_b(p); };
            let t3 = go { let _ = task_c(ind); };
            t1.wait();
            t2.wait();
            t3.wait();
        }
    }
    return 0;
}
pub fn main() -> i64 { return run_host(); }
"#;
    let scc_spec = r#"
#spec task_a {
    requires p.a == 1
    stable p.a
    ensures result == 1
}
#spec task_b {
    requires p.b == 1
    stable p.b
    ensures result == 1
}
#spec task_c {
    stable ind.val
    ensures result == 0
}
"#;
    let rep_scc_ok = prove_source(
        "item10_mutual_scc_clean_proves",
        src_scc_clean,
        Some(scc_spec),
        &opts_cvc5_strict(),
    );
    let p_scc_ok = rep_scc_ok
        .proved
        .as_ref()
        .unwrap_or_else(|| panic!("diags={:?}", rep_scc_ok.diagnostics));
    assert_eq!(
        p_scc_ok.policy_verdict(),
        ProveVerdict::Proved,
        "clean mutual-induction SCC + independent task_c must all prove! failures={:?}, obs={:?}",
        p_scc_ok.trust_ledger.failures,
        p_scc_ok.trust_ledger.obligations
    );

    // Mutate `task_a` to break `p.b` via an opaque callback `cb(p)` -> ENTIRE mutual SCC
    // (`task_a`'s `p.a` AND `task_b`'s `p.b`) MUST fail, while `task_c`'s `ind.val` stays PROVED!
    let src_scc_broken = r#"
pub struct Pair { pub a: i64, pub b: i64, }
pub struct Indep { pub val: i64, }

pub fn task_a<@w>(p: Pair@w, cb: (dyn Fn^(Pair@w) -> i64)@w) -> i64 {
    if p.a != 1 {
        p.b = 9;
    }
    let _ = cb(p);
    yield_now();
    return p.a;
}

pub fn task_b<@w>(p: Pair@w) -> i64 {
    if p.b != 1 {
        p.a = 9;
    }
    yield_now();
    return p.b;
}

pub fn task_c<@w>(ind: Indep@w) -> i64 {
    let before = ind.val;
    yield_now();
    return ind.val -% before;
}

pub fn run_host() -> i64 {
    w: {
        let p = Pair { a: 1, b: 1 }@w;
        let ind = Indep { val: 42 }@w;
        let cb: (dyn Fn^(Pair@w) -> i64)@w = ((q: Pair@w) => {
            q.b = 9;
            return q.a;
        })@w;
        serial @w {
            let t1 = go { let _ = task_a(p, cb); };
            let t2 = go { let _ = task_b(p); };
            let t3 = go { let _ = task_c(ind); };
            t1.wait();
            t2.wait();
            t3.wait();
        }
    }
    return 0;
}
pub fn main() -> i64 { return run_host(); }
"#;
    let rep_scc_bad = prove_source(
        "item10_mutual_scc_callback_invalidates_scc_keeps_indep",
        src_scc_broken,
        Some(scc_spec),
        &opts_z3(),
    );
    let p_scc_bad = rep_scc_bad
        .proved
        .as_ref()
        .unwrap_or_else(|| panic!("diags={:?}", rep_scc_bad.diagnostics));
    assert_eq!(rep_scc_bad.verdict(), Some(ProveVerdict::Failed));
    let failed_owners: Vec<&str> = p_scc_bad
        .trust_ledger
        .failures
        .iter()
        .filter_map(|f| f.owner.as_deref())
        .collect();
    assert!(
        failed_owners.iter().any(|o| o.ends_with("task_a"))
            && failed_owners.iter().any(|o| o.ends_with("task_b")),
        "callback breaking mutual SCC must invalidate BOTH task_a and task_b! failures={:?}",
        p_scc_bad.trust_ledger.failures
    );
    assert!(
        p_scc_bad.trust_ledger.obligations.iter().any(|o| {
            o.name.contains("stable_closed::task_c")
                && matches!(
                    o.status,
                    ObligationStatus::ProvedAlethe
                        | ObligationStatus::ProvedSmtTrusted
                        | ObligationStatus::ProvedKernel
                )
        }),
        "independent root `task_c` MUST remain proved when mutual SCC fails! obs={:?}",
        p_scc_bad.trust_ledger.obligations
    );
}

// ============================================================================
// Item 11: `defer` Return Ordering, Cleanup Trap, & External Total-Return Consistency
// ============================================================================

#[test]
fn item11_defer_return_ordering_and_external_total_return_consistency() {
    // 1. `defer` mutates state AFTER return value is computed: normal exit observes
    //    `result == 1` AND post-state `s.v == 7`!
    let src_defer = r#"
pub struct State { pub v: i64, }

pub fn ret_then_defer(s: State~) -> i64 {
    s.v = 1;
    defer {
        s.v = 7;
    }
    return s.v;
}

pub fn defer_trap(s: State~) -> i64 {
    defer {
        let m: i32 = 2147483647i32;
        let _ = m + 1i32;
    }
    return s.v;
}

pub fn main() -> i64 { return 0; }
"#;
    let rep_defer_ok = prove_source(
        "item11_defer_result_and_post_state",
        src_defer,
        Some("#spec ret_then_defer { ensures result == 1 && s.v == 7 }"),
        &opts_cvc5_strict(),
    );
    assert_eq!(
        rep_defer_ok.verdict(),
        Some(ProveVerdict::Proved),
        "`result` must be computed before `defer` runs (1) while post-state observes `defer` write (7)! failures={:?}",
        rep_defer_ok
            .proved
            .as_ref()
            .map(|p| &p.trust_ledger.failures)
    );

    // 2. Cleanup trap inside `defer` MUST fail `no_trap`!
    let rep_defer_trap = prove_source(
        "item11_defer_trap_fails_no_trap",
        src_defer,
        Some("#spec defer_trap { no_trap }"),
        &opts_cvc5_strict(),
    );
    assert_eq!(
        rep_defer_trap.verdict(),
        Some(ProveVerdict::Failed),
        "overflow inside `defer` cleanup MUST FAIL `no_trap`!"
    );

    // 3. External total-return consistency: conflicting `#spec` blocks on overlapping inputs
    //    MUST be rejected, while disjoint `#spec` blocks MUST be accepted!
    let src_ext_conflict = r#"
extern "C" fn c_ext(x: i64) -> i64;
#spec c_ext {
    requires x >= 0
    ensures result == 0
}
#spec c_ext {
    requires x <= 10
    ensures result == 1
}
pub fn wrap(x: i64) -> i64 {
    trust { return c_ext(x); }
}
#spec wrap {
    requires x >= 0
    ensures result == 0
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_ext_bad = prove_source(
        "item11_extern_conflicting_blocks_rejected",
        src_ext_conflict,
        None,
        &opts_z3(),
    );
    assert_eq!(
        rep_ext_bad.verdict(),
        Some(ProveVerdict::Failed),
        "two conflicting `#spec` blocks on overlapping extern inputs (`result == 0` vs `result == 1`) MUST be rejected!"
    );

    let src_ext_disjoint = r#"
extern "C" fn c_ext(x: i64) -> i64;
#spec c_ext {
    requires x < 0
    ensures result == 0
}
#spec c_ext {
    requires x >= 0
    ensures result == 1
}
pub fn wrap(x: i64) -> i64 {
    trust { return c_ext(x); }
}
#spec wrap {
    requires x >= 0
    ensures result == 1
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_ext_ok = prove_source(
        "item11_extern_disjoint_blocks_accepted",
        src_ext_disjoint,
        None,
        &opts_cvc5_strict(),
    );
    let p_ext_ok = rep_ext_ok
        .proved
        .as_ref()
        .unwrap_or_else(|| panic!("diags={:?}", rep_ext_ok.diagnostics));
    assert!(
        matches!(
            rep_ext_ok.verdict(),
            Some(ProveVerdict::Proved | ProveVerdict::ProvedWithAssumptions)
        ) && p_ext_ok.trust_ledger.failures.is_empty(),
        "two disjoint `#spec` blocks on extern fn must be accepted with zero failures! verdict={:?}, failures={:?}",
        rep_ext_ok.verdict(),
        p_ext_ok.trust_ledger.failures
    );
}

// ============================================================================
// Item 13: Passive SSA DAG-Merged Branch Scaling (7..64 Branches under cvc5 --strict)
// ============================================================================

#[test]
fn item13_passive_ssa_branch_scaling_7_to_64_cvc5_strict() {
    for &n in &[7usize, 16, 32, 64] {
        let params: String = (0..n)
            .map(|i| format!("b{i}: bool"))
            .collect::<Vec<_>>()
            .join(", ");
        let mut body = String::from("    var x: bool = false;\n");
        for i in 0..n {
            body.push_str(&format!("    if b{i} {{ x = true; }}\n"));
        }
        body.push_str("    return x;\n");
        let src = format!(
            "pub fn branches_{n}({params}) -> bool {{\n{body}}}\npub fn main() -> i64 {{ return 0; }}\n"
        );

        // Positive: `ensures b0 ==> result` MUST prove cleanly with cvc5+Alethe, 1 VC, ZERO truncation!
        let _ = zil_prove::passive_ssa::take_passive_ssa_metrics();
        let t0 = Instant::now();
        let rep_pos = prove_source(
            &format!("item13_branches_{n}_pos"),
            &src,
            Some(&format!("#spec branches_{n} {{ ensures b0 ==> result }}")),
            &opts_cvc5_strict(),
        );
        let pos_ms = t0.elapsed().as_millis();
        let metrics = zil_prove::passive_ssa::take_passive_ssa_metrics();
        let m = metrics
            .iter()
            .find(|m| m.function.ends_with(&format!("branches_{n}")))
            .unwrap_or_else(|| panic!("expected PassiveSsaMetrics for branches_{n}: {metrics:?}"));
        let p_pos = rep_pos
            .proved
            .as_ref()
            .unwrap_or_else(|| panic!("diags={:?}", rep_pos.diagnostics));
        assert_eq!(
            rep_pos.verdict(),
            Some(ProveVerdict::Proved),
            "branches_{n} positive MUST prove under cvc5 --strict! failures={:?}",
            p_pos.trust_ledger.failures
        );
        assert_eq!(
            m.vc_count, 1,
            "Passive SSA must emit exactly 1 merged VC for {n} sequential branches, got {}",
            m.vc_count
        );

        // Negative: `ensures b0 ==> !result` MUST refute with concrete counterexample!
        let t1 = Instant::now();
        let rep_neg = prove_source(
            &format!("item13_branches_{n}_neg"),
            &src,
            Some(&format!("#spec branches_{n} {{ ensures b0 ==> !result }}")),
            &opts_cvc5_strict(),
        );
        let neg_ms = t1.elapsed().as_millis();
        let p_neg = rep_neg
            .proved
            .as_ref()
            .unwrap_or_else(|| panic!("diags={:?}", rep_neg.diagnostics));
        assert_eq!(
            rep_neg.verdict(),
            Some(ProveVerdict::Failed),
            "branches_{n} negative MUST fail with counterexample!"
        );
        assert!(
            p_neg
                .trust_ledger
                .failures
                .iter()
                .any(|f| f.kind == FailureKind::Counterexample),
            "branches_{n} negative must locate Counterexample failure: {:?}",
            p_neg.trust_ledger.failures
        );

        assert!(
            p_pos.metrics.alethe_certificate_bytes > 0,
            "branches_{n} strict Alethe proof must report non-zero cert_bytes"
        );
        eprintln!(
            "[Item 13] n={n:>2}: nodes={:>3} edges={:>3} merges={:>2} vcs={} pos={}ms neg={}ms cert_bytes={} replay_ms={}",
            m.nodes,
            m.edges,
            m.merge_points,
            m.vc_count,
            pos_ms,
            neg_ms,
            p_pos.metrics.alethe_certificate_bytes,
            p_pos.metrics.alethe_replay_ms
        );
    }
}

// ============================================================================
// Item 16: `stable xs[0]` Self Yield-Pre, Peer Truncate, Post-Resume, & Missing
// ============================================================================

#[test]
fn item16_stable_vec_index_domain_peer_and_post_resume() {
    // 1. Self clears `xs` before yield -> Step 1 `D(xs[0], s)` FAILS!
    let src_self_clear = r#"
pub struct Holder { pub xs: Vec<i64>, }

pub fn task_self_clear<@w>(h: Holder@w) -> i64 {
    h.xs.truncate(0);
    yield_now();
    return 0;
}

pub fn main() -> i64 { return 0; }
"#;
    let rep_self = prove_source(
        "item16_self_truncate_before_yield_fails",
        src_self_clear,
        Some(
            "#spec task_self_clear { requires h.xs.len() > 0\n stable h.xs[0]\n ensures result == 0 }",
        ),
        &opts_z3(),
    );
    assert_eq!(
        rep_self.verdict(),
        Some(ProveVerdict::Failed),
        "truncating `h.xs` before yield MUST FAIL Step 1 `D(h.xs[0], s)`!"
    );

    // 2. Peer clears `h.xs` in closed host -> Step 2 env preservation FAILS!
    let src_peer_clear = r#"
pub struct Holder { pub xs: Vec<i64>, }

pub fn peer_clearer<@w>(h: Holder@w) {
    h.xs.truncate(0);
    yield_now();
}

pub fn reader<@w>(h: Holder@w) -> i64 {
    yield_now();
    return 0;
}

pub fn run_host() -> i64 {
    w: {
        var v: Vec<i64> = Vec.new();
        v.push(10);
        let h = Holder { xs: v }@w;
        serial @w {
            let t1 = go { peer_clearer(h); };
            let t2 = go { let _ = reader(h); };
            t1.wait();
            t2.wait();
        }
    }
    return 0;
}
pub fn main() -> i64 { return run_host(); }
"#;
    let rep_peer = prove_source(
        "item16_peer_truncate_fails",
        src_peer_clear,
        Some("#spec reader { requires h.xs.len() > 0\n stable h.xs[0]\n ensures result == 0 }"),
        &opts_z3(),
    );
    assert_eq!(
        rep_peer.verdict(),
        Some(ProveVerdict::Failed),
        "peer task calling `h.xs.truncate(0)` MUST FAIL `stable h.xs[0]` preservation!"
    );

    // 3. Unmodified `h.xs` in closed host -> PROVES!
    let src_unmod = r#"
pub struct Holder { pub xs: Vec<i64>, pub tag: i64, }

pub fn peer_noop<@w>(h: Holder@w) {
    h.tag = 5;
    yield_now();
}

pub fn reader<@w>(h: Holder@w) -> i64 {
    yield_now();
    return 0;
}

pub fn run_host() -> i64 {
    w: {
        var v: Vec<i64> = Vec.new();
        v.push(10);
        let h = Holder { xs: v, tag: 0 }@w;
        serial @w {
            let t1 = go { peer_noop(h); };
            let t2 = go { let _ = reader(h); };
            t1.wait();
            t2.wait();
        }
    }
    return 0;
}
pub fn main() -> i64 { return run_host(); }
"#;
    let rep_unmod = prove_source(
        "item16_unmodified_proves",
        src_unmod,
        Some("#spec reader { requires h.xs.len() > 0\n stable h.xs[0]\n ensures result == 0 }"),
        &opts_cvc5_strict(),
    );
    let p_unmod = rep_unmod
        .proved
        .as_ref()
        .unwrap_or_else(|| panic!("diags={:?}", rep_unmod.diagnostics));
    assert_eq!(
        p_unmod.policy_verdict(),
        ProveVerdict::Proved,
        "unmodified `h.xs` in closed host must prove `stable h.xs[0]`! failures={:?}",
        p_unmod.trust_ledger.failures
    );

    // 4. Cleared ONLY after the last resume (no subsequent yield/read) -> PROVES!
    let src_post_clear = r#"
pub struct Holder { pub xs: Vec<i64>, }

pub fn clear_after_resume<@w>(h: Holder@w) -> i64 {
    yield_now();
    h.xs.truncate(0);
    return 0;
}

pub fn run_host() -> i64 {
    w: {
        var v: Vec<i64> = Vec.new();
        v.push(10);
        let h = Holder { xs: v }@w;
        serial @w {
            let t = go { let _ = clear_after_resume(h); };
            t.wait();
        }
    }
    return 0;
}
pub fn main() -> i64 { return run_host(); }
"#;
    let rep_post = prove_source(
        "item16_truncate_after_last_resume_passes",
        src_post_clear,
        Some(
            "#spec clear_after_resume { requires h.xs.len() > 0\n stable h.xs[0]\n ensures result == 0 }",
        ),
        &opts_cvc5_strict(),
    );
    let p_post = rep_post
        .proved
        .as_ref()
        .unwrap_or_else(|| panic!("diags={:?}", rep_post.diagnostics));
    assert_eq!(
        p_post.policy_verdict(),
        ProveVerdict::Proved,
        "truncating `h.xs` ONLY after last resume (no subsequent yield) must prove! failures={:?}",
        p_post.trust_ledger.failures
    );

    // 5. `stable missing[0]` -> SpecError!
    let rep_missing = prove_source(
        "item16_stable_missing_spec_error",
        src_unmod,
        Some("#spec reader { stable missing[0]\n ensures result == 0 }"),
        &opts_z3(),
    );
    assert_eq!(
        rep_missing.proved.as_ref().unwrap().policy_verdict(),
        ProveVerdict::SpecError,
        "`stable missing[0]` must fail with SpecError!"
    );
}

// ============================================================================
// F4: Transparent Pure Helper Unfolding & Retired AST / `#proof` Negative Controls
// ============================================================================

#[test]
fn f4_transparent_pure_helper_and_retired_unsafe_proof_controls() {
    // 1. Small pure intra-package helper (2 call layers) stays provable transparently
    //    (including `no_trap` guard propagation under `cvc5 --strict`)!
    let src_helper = r#"
fn helper_inner(a: i64) -> i64 {
    return a + 1;
}

fn helper_outer(x: i64) -> i64 {
    return helper_inner(x) + 2;
}

pub fn caller(x: i64) -> i64 {
    return helper_outer(x);
}

pub fn main() -> i64 { return 0; }
"#;
    let rep_helper = prove_source(
        "f4_transparent_pure_helper_2_layers",
        src_helper,
        Some("#spec caller { requires x >= 0 && x <= 1000\n no_trap\n ensures result == x + 3 }"),
        &opts_cvc5_strict(),
    );
    assert_eq!(
        rep_helper.verdict(),
        Some(ProveVerdict::Proved),
        "transparent pure helper (2 layers) must prove under cvc5 --strict! failures={:?}",
        rep_helper.proved.as_ref().map(|p| &p.trust_ledger.failures)
    );

    // 2. `UnsafeEnter` (`trust { ... }`) without `PtrAdd`/`PtrCast`/`AddrOf` MUST STILL verify `ensures`!
    let src_trust_gap = r#"
pub fn trust_false_ensures(x: i64) -> i64 {
    trust {
        return x;
    }
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_trust_fail = prove_source(
        "f4_unsafe_enter_false_ensures_must_fail",
        src_trust_gap,
        Some("#spec trust_false_ensures { ensures result == x +% 1 }"),
        &opts_z3(),
    );
    assert_eq!(
        rep_trust_fail.verdict(),
        Some(ProveVerdict::Failed),
        "`trust {{ return x; }}` with false `ensures` MUST FAIL (UnsafeEnter fall-through gap closed)!"
    );

    // 3. Raw-pointer/`trust` function with empty `ensures` MUST be `Incomplete` (NEVER auto-proved!).
    let rep_trust_empty = prove_source(
        "f4_unsafe_enter_empty_ensures_incomplete",
        src_trust_gap,
        Some("#spec trust_false_ensures { requires x > 0\n no_alloc }"),
        &opts_z3(),
    );
    assert_eq!(
        rep_trust_empty.verdict(),
        Some(ProveVerdict::Incomplete),
        "`trust` function with empty `ensures` MUST NOT auto-prove safety (must be Incomplete)!"
    );

    // 4. Inline `#proof { refl }` and `#proof { smt }` MUST NOT award `ProvedKernel`!
    let src_proof_bypass = r#"
pub fn bare_refl(x: i64) -> i64 {
    #proof { refl }
    return x;
}
pub fn bare_smt(x: i64) -> i64 {
    #proof { smt }
    return x;
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_pb = prove_source(
        "f4_inline_proof_bypass_retired",
        src_proof_bypass,
        None,
        &opts_z3(),
    );
    let p_pb = rep_pb
        .proved
        .as_ref()
        .unwrap_or_else(|| panic!("diags={:?}", rep_pb.diagnostics));
    assert_eq!(
        rep_pb.verdict(),
        Some(ProveVerdict::Incomplete),
        "bare `#proof {{ refl }}` / `#proof {{ smt }}` MUST be Incomplete, NEVER Proved! obs={:?}",
        p_pb.trust_ledger.obligations
    );
    assert!(
        !p_pb
            .trust_ledger
            .obligations
            .iter()
            .any(|o| o.status == ObligationStatus::ProvedKernel),
        "bare `#proof {{ refl }}` / `#proof {{ smt }}` MUST NOT award ProvedKernel! obs={:?}",
        p_pb.trust_ledger.obligations
    );
}
