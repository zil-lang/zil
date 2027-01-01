//! End-to-end native, negative borrow, runtime-trap, and adversarial certificate/wire
//! tests for on-demand checked integer arithmetic separation certificates (`BlockArithCert`).

mod contract_semantics_support;

use contract_semantics_support::{
    build_and_run_dual_with_c, check_rejected, temp_dir, write_source,
};
use std::process::{Command, Stdio};
use zil_base::ResultCategory;
use zil_check::{CheckBudget, CheckErrorKind, check_module};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};
use zil_ir::body::{
    ArithGoal, ArithTerm, BlockArithCert, BlockId, LinearIneqClaim, LoanOrigin, Local,
    WIRE_VERSION, decode_certificate, encode_certificate,
};
use zil_solve::{Budget as SolveBudget, solve_module};
use zil_typeck::lower_source;

#[test]
fn checked_index_separation_positive_patterns_execute_natively() {
    let dir = temp_dir("checked-index-sep-pos");
    let src = r#"
fn chained_vec_mut(v: Vec<i64>~, i: i64, k: i64, j: i64) -> i64 {
    if 0 <= i && i < k && k <= j && j < v.len() {
        let a: i64~ = v.at_mut(i);
        let b: i64~ = v.at_mut(j);
        a.* = a.* + 10;
        b.* = b.* + 20;
        return a.* + b.*;
    }
    return 0;
}

fn chained_vec_mut_and_shared(v: Vec<i64>~, i: i64, k: i64, j: i64) -> i64 {
    if 0 <= i && i < k && k <= j && j < v.len() {
        let a: i64~ = v.at_mut(i);
        let b: i64^ = v.at(j);
        a.* = a.* + b.*;
        return a.*;
    }
    return 0;
}

fn constant_separated_vec_mut(v: Vec<i64>~, i: i64, j: i64) -> i64 {
    if 0 <= i && i <= 1 && 2 <= j && j < v.len() {
        let a: i64~ = v.at_mut(i);
        let b: i64~ = v.at_mut(j);
        a.* = a.* + 1;
        b.* = b.* + 2;
        return a.* + b.*;
    }
    return 0;
}

fn widening_separated_vec_mut(v: Vec<i64>~, a_u8: u8, m_u8: u8, b_u8: u8) -> i64 {
    if a_u8 < m_u8 && m_u8 <= b_u8 {
        let i: i64 = i64(a_u8);
        let j: i64 = i64(b_u8);
        if j < v.len() {
            let a: i64~ = v.at_mut(i);
            let b: i64~ = v.at_mut(j);
            a.* = a.* * 2;
            b.* = b.* * 3;
            return a.* + b.*;
        }
    }
    return 0;
}

fn equality_bridge_vec_mut(v: Vec<i64>~, i: i64, k: i64, j: i64) -> i64 {
    if 0 <= i && i == k && k < j && j < v.len() {
        let a: i64~ = v.at_mut(i);
        let b: i64~ = v.at_mut(j);
        a.* = a.* + 5;
        b.* = b.* + 6;
        return a.* + b.*;
    }
    return 0;
}

fn diamond_freshness_vec_mut(v: Vec<i64>~, i: i64, k: i64, j: i64, flag: bool) -> i64 {
    if 0 <= i && i < k && k <= j && j < v.len() {
        let a: i64~ = v.at_mut(i);
        var bonus: i64 = 0;
        if flag {
            bonus = 3;
        } else {
            bonus = 4;
        }
        let b: i64~ = v.at_mut(j);
        a.* = a.* + bonus;
        b.* = b.* + 1;
        return a.* + b.*;
    }
    return 0;
}

fn chained_slice_mut_and_swap(s: [i64]~, i: usize, k: usize, j: usize) -> i64 {
    if i < k && k <= j && j < usize(s.len()) {
        let a: i64~ = s[i]~;
        let b: i64~ = s[j]~;
        a.* = a.* + 1;
        b.* = b.* + 2;
    }
    if i < k && k <= j && j < usize(s.len()) {
        swap(s[i], s[j]);
        return s[i] + s[j];
    }
    return 0;
}

fn ordinary_loop_no_linear_facts(n: i64) -> i64 {
    var acc: i64 = 0;
    var i: i64 = 0;
    while i < n {
        let t = i + 1;
        acc = acc + t;
        i = i + 1;
    }
    return acc;
}

pub fn main() -> i32 {
    var v: Vec<i64> = Vec.new();
    v.push(1);
    v.push(2);
    v.push(3);
    v.push(4);
    v.push(5);

    if chained_vec_mut(v~, 0, 2, 3) != 35 { return 1; }
    if v[0] != 11 || v[3] != 24 { return 2; }

    if chained_vec_mut_and_shared(v~, 1, 2, 4) != 7 { return 3; }
    if v[1] != 7 { return 4; }

    if constant_separated_vec_mut(v~, 0, 2) != 17 { return 5; }
    if v[0] != 12 || v[2] != 5 { return 6; }

    if widening_separated_vec_mut(v~, 1u8, 2u8, 2u8) != 29 { return 7; }
    if v[1] != 14 || v[2] != 15 { return 8; }

    if equality_bridge_vec_mut(v~, 0, 0, 4) != 28 { return 9; }
    if v[0] != 17 || v[4] != 11 { return 10; }

    if diamond_freshness_vec_mut(v~, 0, 1, 3, true) != 45 { return 11; }
    if v[0] != 20 || v[3] != 25 { return 12; }

    let ms: [i64]~ = v.as_mut_slice();
    if chained_slice_mut_and_swap(ms, 0, 2, 4) != 34 { return 13; }
    if v[0] != 13 || v[4] != 21 { return 14; }

    if ordinary_loop_no_linear_facts(5) != 15 { return 15; }
    return 0;
}
"#;
    let entry = write_source(&dir, "pos.zil", src);
    let (code, stdout) = build_and_run_dual_with_c(&dir, &entry, &[]);
    assert_eq!(code, 0, "native execution failed with exit code {code}");
    assert!(stdout.is_empty());

    // Inspect certificates directly:
    // 1. Chained-index functions emit verified `arith_certs` that roundtrip over wire v8.
    // 2. Ordinary functions emit ZERO `arith_certs` and ZERO `inv.lin_facts` (fast path untouched).
    let lowered = lower_source("pos.zil", src).expect("lowers");
    let cert = solve_module(&lowered.module, SolveBudget { steps: 200_000 }).expect("solves");
    check_module(
        lowered.module.clone(),
        &cert,
        CheckBudget { steps: 200_000 },
    )
    .expect("honest certificate checks");

    let wire = encode_certificate(&cert);
    let decoded = decode_certificate(&wire).expect("decode v8 cert");
    assert_eq!(decoded, cert, "certificate wire roundtrip mismatch");
    check_module(
        lowered.module.clone(),
        &decoded,
        CheckBudget { steps: 200_000 },
    )
    .expect("decoded certificate checks");

    let mut saw_arith_cert = false;
    let mut saw_ordinary = false;
    for fc in &cert.functions {
        let name = &lowered.module.functions[fc.function.index()].name;
        if name.contains("chained_vec_mut") && !name.contains("shared") {
            assert!(
                !fc.arith_certs.is_empty(),
                "expected chained_vec_mut to emit an arithmetic separation certificate"
            );
            saw_arith_cert = true;
        }
        if name.contains("ordinary_loop_no_linear_facts") {
            assert!(
                fc.arith_certs.is_empty(),
                "ordinary function must not emit arith_certs"
            );
            assert!(
                fc.invariants.iter().all(|inv| inv.lin_facts.is_empty()),
                "ordinary function must stay on fast path with empty lin_facts"
            );
            saw_ordinary = true;
        }
    }
    assert!(saw_arith_cert, "did not locate chained_vec_mut");
    assert!(saw_ordinary, "did not locate ordinary_loop_no_linear_facts");
}

#[test]
fn checked_index_separation_negative_cases_are_rejected() {
    let dir = temp_dir("checked-index-sep-neg");

    let cases: &[(&str, &str)] = &[
        (
            "same_index_le",
            r#"
fn bad(v: Vec<i64>~, i: i64, j: i64) -> i64 {
    if 0 <= i && i <= j && j < v.len() {
        let a: i64~ = v.at_mut(i);
        let b: i64~ = v.at_mut(j);
        a.* = 1;
        b.* = 2;
        return a.* + b.*;
    }
    return 0;
}
pub fn main() -> i32 { return 0; }
"#,
        ),
        (
            "same_index_eq",
            r#"
fn bad(v: Vec<i64>~, i: i64, j: i64) -> i64 {
    if 0 <= i && i == j && j < v.len() {
        let a: i64~ = v.at_mut(i);
        let b: i64~ = v.at_mut(j);
        a.* = 1;
        b.* = 2;
        return a.* + b.*;
    }
    return 0;
}
pub fn main() -> i32 { return 0; }
"#,
        ),
        (
            "wrapping_add_does_not_separate",
            r#"
fn bad(v: Vec<i64>~, i: i64) -> i64 {
    let j: i64 = i +% 1;
    let a: i64~ = v.at_mut(i);
    let b: i64~ = v.at_mut(j);
    a.* = 1;
    b.* = 2;
    return a.* + b.*;
}
pub fn main() -> i32 { return 0; }
"#,
        ),
        (
            "wrapping_sub_does_not_separate",
            r#"
fn bad(v: Vec<i64>~, i: i64) -> i64 {
    let j: i64 = i -% 1;
    let a: i64~ = v.at_mut(i);
    let b: i64~ = v.at_mut(j);
    a.* = 1;
    b.* = 2;
    return a.* + b.*;
}
pub fn main() -> i32 { return 0; }
"#,
        ),
        (
            "exploit_add_u8_wrap_does_not_separate",
            r#"
fn bad(v: Vec<i64>~) -> i64 {
    let x: u8 = 128u8;
    let y: u8 = x + x;
    let i: i64 = 0;
    let j: i64 = i64(y);
    let a: i64~ = v.at_mut(i);
    let b: i64~ = v.at_mut(j);
    a.* = 111;
    b.* = 222;
    return a.*;
}
pub fn main() -> i32 { return 0; }
"#,
        ),
        (
            "exploit_mul_i64_wrap_does_not_separate",
            r#"
fn bad(v: Vec<i64>~, x: i64) -> i64 {
    if 1 <= x {
        let y: i64 = 2 * x;
        let j: i64 = 2 * y;
        let i: i64 = 0;
        let a: i64~ = v.at_mut(i);
        let b: i64~ = v.at_mut(j);
        a.* = 111;
        b.* = 222;
        return a.*;
    }
    return 0;
}
pub fn main() -> i32 { return 0; }
"#,
        ),
        (
            "exploit_sub_u8_wrap_does_not_separate",
            r#"
fn bad(v: Vec<i64>~) -> i64 {
    let z: u8 = 0u8;
    let y: u8 = z - 1u8;
    let k: u8 = 255u8;
    let i: i64 = i64(y);
    let j: i64 = i64(k);
    let a: i64~ = v.at_mut(i);
    let b: i64~ = v.at_mut(j);
    a.* = 111;
    b.* = 222;
    return a.*;
}
pub fn main() -> i32 { return 0; }
"#,
        ),
        (
            "untrapped_add_offset_does_not_separate",
            r#"
fn bad(v: Vec<i64>~, i: i64) -> i64 {
    let j: i64 = i + 1;
    if 0 <= i && j < v.len() {
        let a: i64~ = v.at_mut(i);
        let b: i64~ = v.at_mut(j);
        a.* = 1;
        b.* = 2;
        return a.* + b.*;
    }
    return 0;
}
pub fn main() -> i32 { return 0; }
"#,
        ),
        (
            "narrowing_truncation_u8_collision",
            r#"
fn bad(v: Vec<i64>~, i: i64, j: i64) -> i64 {
    if i < j {
        let a_idx: u8 = u8(i);
        let b_idx: u8 = u8(j);
        let x: i64 = i64(a_idx);
        let y: i64 = i64(b_idx);
        let a: i64~ = v.at_mut(x);
        let b: i64~ = v.at_mut(y);
        a.* = 1;
        b.* = 2;
        return a.* + b.*;
    }
    return 0;
}
pub fn main() -> i32 { return 0; }
"#,
        ),
        (
            "mutate_index_after_vec_borrow",
            r#"
fn bad(v: Vec<i64>~, idx_a: i64, j: i64) -> i64 {
    var i: i64 = idx_a;
    let a: i64~ = v.at_mut(i);
    i = 0;
    if i < j {
        let b: i64~ = v.at_mut(j);
        a.* = 1;
        b.* = 2;
        return a.* + b.*;
    }
    return a.*;
}
pub fn main() -> i32 { return 0; }
"#,
        ),
        (
            "mutate_index_after_slice_index_borrow",
            r#"
fn bad(s: [i64]~, idx_a: usize, j: usize) -> i64 {
    var i: usize = idx_a;
    let a: i64~ = s[i]~;
    i = 0;
    if i < j {
        let b: i64~ = s[j]~;
        a.* = 1;
        b.* = 2;
        return a.* + b.*;
    }
    return a.*;
}
pub fn main() -> i32 { return 0; }
"#,
        ),
        (
            "alias_write_to_index_after_vec_borrow",
            r#"
fn bad(v: Vec<i64>~, idx_a: i64, j: i64) -> i64 {
    var i: i64 = idx_a;
    let a: i64~ = v.at_mut(i);
    if true {
        let pi: i64~ = i~;
        pi.* = 0;
    }
    if i < j {
        let b: i64~ = v.at_mut(j);
        a.* = 1;
        b.* = 2;
        return a.* + b.*;
    }
    return a.*;
}
pub fn main() -> i32 { return 0; }
"#,
        ),
        (
            "reallocation_push_while_elem_borrowed",
            r#"
fn bad(v: Vec<i64>~, i: i64, j: i64) -> i64 {
    if 0 <= i && i < j && j < v.len() {
        let a: i64~ = v.at_mut(i);
        v.push(99);
        return a.*;
    }
    return 0;
}
pub fn main() -> i32 { return 0; }
"#,
        ),
        (
            "reallocation_reserve_while_elem_borrowed",
            r#"
fn bad(v: Vec<i64>~, i: i64) -> i64 {
    let a: i64~ = v.at_mut(i);
    _ = v.reserve(64);
    return a.*;
}
pub fn main() -> i32 { return 0; }
"#,
        ),
        (
            "two_phase_unactivated_reserve_on_vec",
            r#"
fn bad(v: Vec<i64>~, i: i64, j: i64) -> i64 {
    if 0 <= i && i < j && j < v.len() {
        v.at_mut({
            let a: i64~ = v.at_mut(i);
            a.* = 1;
            j
        }).* = 2;
    }
    return 0;
}
pub fn main() -> i32 { return 0; }
"#,
        ),
        (
            "loop_shared_borrow_stale_refresh_attack",
            r#"
fn bad(v: Vec<i64>~) -> i64 {
    var saved: Option<i64^> = Option.None();
    var k: i64 = 0;
    while k < 2 {
        let s: i64^ = v.at(k);
        if k == 0 {
            saved = Option.Some(s);
        }
        k = k + 1;
    }
    // Here k == 2 so 0 < k, yet `saved` holds an older instance of the same shared loan at index 0!
    if 0 < k {
        let m: i64~ = v.at_mut(0);
        m.* = 99;
        saved match {
            Option.Some(r) => { return r.* + m.*; }
            Option.None() => { return m.*; }
        };
    }
    return 0;
}
pub fn main() -> i32 { return 0; }
"#,
        ),
        (
            "loop_second_iteration_overwrite_keeps_borrow_live",
            r#"
fn bad(v: Vec<i64>~) -> i64 {
    var held: i64~ = v.at_mut(0);
    var i: i64 = 1;
    while i < 3 {
        let next: i64~ = v.at_mut(i);
        held.* = held.* + 1;
        held = next;
        i = i + 1;
    }
    return held.*;
}
pub fn main() -> i32 { return 0; }
"#,
        ),
        (
            "cross_suspend_yield_with_live_domain_vec_elem_borrow",
            r#"
serial S {
    v: Vec<i64>,
}
async fn bad(s: S^, i: i64, j: i64) -> i64 {
    in s {
        if 0 <= i && i < j && j < s.v.len() {
            let a: i64~ = s.v.at_mut(i);
            yield_now();
            return a.*;
        }
        return 0;
    }
}
pub fn main() -> i32 { return 0; }
"#,
        ),
    ];

    for (name, src) in cases {
        check_rejected(&dir, name, src, ResultCategory::SafeReject, "E");
    }
}

#[test]
fn checked_index_separation_preserves_runtime_bounds_and_negative_traps() {
    let dir = temp_dir("checked-index-sep-traps");

    let cases: &[(&str, &str)] = &[
        (
            "negative_index_still_traps",
            r#"
pub fn main() -> i32 {
    var v: Vec<i64> = Vec.new();
    v.push(10);
    v.push(20);
    let i: i64 = -1;
    let k: i64 = 0;
    let j: i64 = 1;
    if i < k && k <= j {
        let a: i64~ = v.at_mut(i);
        let b: i64~ = v.at_mut(j);
        a.* = 1;
        b.* = 2;
    }
    return 0;
}
"#,
        ),
        (
            "len_oob_index_still_traps",
            r#"
pub fn main() -> i32 {
    var v: Vec<i64> = Vec.new();
    v.push(10);
    v.push(20);
    let i: i64 = 0;
    let k: i64 = 1;
    let j: i64 = v.len();
    if i < k && k <= j {
        let a: i64~ = v.at_mut(i);
        let b: i64~ = v.at_mut(j);
        a.* = 1;
        b.* = 2;
    }
    return 0;
}
"#,
        ),
    ];

    for (name, src) in cases {
        let entry = write_source(&dir, &format!("{name}.zil"), src);
        let exe = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        let mut session = CompilationSession::new();
        let opts = CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O0,
            backend: NativeBackend::Clang,
            output: Some(exe.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        };
        let report = session.compile_path(&entry, &opts);
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "expected {name} to compile (bounds check is runtime), got {:?}",
            report.diagnostics
        );
        let out = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
        assert!(
            !out.status.success(),
            "{name}: expected runtime bounds trap, but exited cleanly with {:?}",
            out.status
        );
    }
}

#[test]
fn checked_index_separation_forged_certificates_and_wire_rejected() {
    // 1. Build a real verified module + certificate that uses BOTH `BlockArithCert`,
    //    `BlockInvariant::lin_facts`, and `BlockInvariant::loan_idx_fresh` across a diamond.
    let src = r#"
fn diamond_chained(v: Vec<i64>~, i: i64, k: i64, j: i64, flag: bool) -> i64 {
    if 0 <= i && i < k && k <= j && j < v.len() {
        let a: i64~ = v.at_mut(i);
        var bonus: i64 = 0;
        if flag {
            bonus = 1;
        } else {
            bonus = 2;
        }
        let b: i64~ = v.at_mut(j);
        a.* = a.* + bonus;
        b.* = b.* + 1;
        return a.* + b.*;
    }
    return 0;
}
"#;
    let lowered = lower_source("diamond_chained.zil", src).expect("lowers");
    let cert = solve_module(&lowered.module, SolveBudget { steps: 200_000 }).expect("solves");
    check_module(
        lowered.module.clone(),
        &cert,
        CheckBudget { steps: 200_000 },
    )
    .expect("honest cert checks");

    let fi = cert
        .functions
        .iter()
        .position(|fc| !fc.arith_certs.is_empty())
        .expect("expected a function with arith_certs");
    let inv_lin_idx = cert.functions[fi]
        .invariants
        .iter()
        .position(|inv| !inv.lin_facts.is_empty())
        .expect("expected a block invariant with lin_facts");
    let inv_fresh_idx = cert.functions[fi]
        .invariants
        .iter()
        .position(|inv| !inv.loan_idx_fresh.is_empty())
        .expect("expected a block invariant with loan_idx_fresh");

    let check_rejected_cert = |label: &str, tampered: &zil_ir::body::Certificate| {
        let res = check_module(
            lowered.module.clone(),
            tampered,
            CheckBudget { steps: 200_000 },
        );
        assert!(
            res.is_err(),
            "forged certificate `{label}` MUST be rejected by independent zil-check"
        );
    };

    // 1a. Stripping arith_certs must fail (LoanConflict).
    {
        let mut c = cert.clone();
        c.functions[fi].arith_certs.clear();
        check_rejected_cert("stripped_arith_certs", &c);
    }

    // 1b. Wrong block id (out-of-range and wrong visited block).
    {
        let mut c = cert.clone();
        c.functions[fi].arith_certs[0].block = BlockId(9999);
        check_rejected_cert("arith_cert_oob_block", &c);
    }
    {
        let mut c = cert.clone();
        c.functions[fi].arith_certs[0].block = BlockId(0);
        c.functions[fi].arith_certs[0].instruction = 0;
        check_rejected_cert("arith_cert_wrong_block_0", &c);
    }

    // 1c. Wrong instruction offset (+1 / out-of-bounds).
    {
        let mut c = cert.clone();
        c.functions[fi].arith_certs[0].instruction = 9999;
        check_rejected_cert("arith_cert_oob_instruction", &c);
    }

    // 1d. Mutated goal: swapped pair, reflexive Lt, reflexive Neq, non-int local, unknown local.
    {
        let mut c = cert.clone();
        let g = c.functions[fi].arith_certs[0].goal;
        c.functions[fi].arith_certs[0].goal = match g {
            ArithGoal::Lt { left: a, right: b } => ArithGoal::Lt { left: b, right: a },
            ArithGoal::Neq { left: a, right: b } => ArithGoal::Lt { left: a, right: b },
            ArithGoal::Le { left: a, right: b } => ArithGoal::Lt { left: b, right: a },
            ArithGoal::NonNeg { value } => ArithGoal::Lt {
                left: value,
                right: value,
            },
            ArithGoal::Unreachable => ArithGoal::Lt {
                left: Local(1),
                right: Local(1),
            },
        };
        check_rejected_cert("arith_cert_reversed_goal", &c);
    }
    {
        let mut c = cert.clone();
        let a = match c.functions[fi].arith_certs[0].goal {
            ArithGoal::Lt { left: a, .. }
            | ArithGoal::Neq { left: a, .. }
            | ArithGoal::Le { left: a, .. }
            | ArithGoal::NonNeg { value: a } => a,
            ArithGoal::Unreachable => Local(1),
        };
        c.functions[fi].arith_certs[0].goal = ArithGoal::Lt { left: a, right: a };
        check_rejected_cert("arith_cert_reflexive_lt", &c);
    }
    {
        let mut c = cert.clone();
        let a = match c.functions[fi].arith_certs[0].goal {
            ArithGoal::Lt { left: a, .. }
            | ArithGoal::Neq { left: a, .. }
            | ArithGoal::Le { left: a, .. }
            | ArithGoal::NonNeg { value: a } => a,
            ArithGoal::Unreachable => Local(1),
        };
        c.functions[fi].arith_certs[0].goal = ArithGoal::Neq { left: a, right: a };
        check_rejected_cert("arith_cert_reflexive_neq", &c);
    }
    {
        let mut c = cert.clone();
        // Local(0) is `v: Vec<i64>~` (non-integer).
        c.functions[fi].arith_certs[0].goal = ArithGoal::Lt {
            left: Local(0),
            right: Local(1),
        };
        check_rejected_cert("arith_cert_non_int_local", &c);
    }
    {
        let mut c = cert.clone();
        c.functions[fi].arith_certs[0].goal = ArithGoal::Lt {
            left: Local(1),
            right: Local(9999),
        };
        check_rejected_cert("arith_cert_unknown_local", &c);
    }

    // 1e. Tampered weights: empty, truncated, zeroed, weight > MAX_CERT_WEIGHT, wrong weight.
    {
        let mut c = cert.clone();
        c.functions[fi].arith_certs[0].weights.clear();
        check_rejected_cert("arith_cert_empty_weights", &c);
    }
    {
        let mut c = cert.clone();
        c.functions[fi].arith_certs[0].weights.pop();
        check_rejected_cert("arith_cert_short_weights", &c);
    }
    {
        let mut c = cert.clone();
        c.functions[fi].arith_certs[0].weights.fill(0);
        check_rejected_cert("arith_cert_zero_weights", &c);
    }
    {
        let mut c = cert.clone();
        if let Some(w) = c.functions[fi].arith_certs[0].weights.first_mut() {
            *w = 65_536;
        }
        check_rejected_cert("arith_cert_weight_over_cap", &c);
    }
    {
        let mut c = cert.clone();
        if let Some(w) = c.functions[fi].arith_certs[0].weights.last_mut() {
            *w = w.saturating_add(1);
        }
        check_rejected_cert("arith_cert_wrong_weight_no_cancel", &c);
    }

    // 1f. Tampered `inv.lin_facts`: duplicate, unsorted, zero-coeff term, tautology, non-int local,
    //     unproved forged fact (EdgeNotCovered).
    {
        let mut c = cert.clone();
        let dup = c.functions[fi].invariants[inv_lin_idx].lin_facts[0].clone();
        c.functions[fi].invariants[inv_lin_idx].lin_facts.push(dup);
        check_rejected_cert("inv_lin_facts_duplicate", &c);
    }
    {
        let mut c = cert.clone();
        let facts = &mut c.functions[fi].invariants[inv_lin_idx].lin_facts;
        if facts.len() >= 2 {
            facts.swap(0, 1);
            check_rejected_cert("inv_lin_facts_unsorted", &c);
        }
    }
    {
        let mut c = cert.clone();
        c.functions[fi].invariants[inv_lin_idx].lin_facts[0].terms[0].coeff = 0;
        check_rejected_cert("inv_lin_facts_zero_coeff", &c);
    }
    {
        let mut c = cert.clone();
        c.functions[fi].invariants[inv_lin_idx]
            .lin_facts
            .push(LinearIneqClaim {
                terms: Vec::new(),
                rhs: 0,
            });
        check_rejected_cert("inv_lin_facts_tautology", &c);
    }
    {
        let mut c = cert.clone();
        c.functions[fi].invariants[inv_lin_idx].lin_facts.insert(
            0,
            LinearIneqClaim {
                terms: vec![ArithTerm {
                    local: Local(0),
                    coeff: 1,
                }],
                rhs: 0,
            },
        );
        check_rejected_cert("inv_lin_facts_non_int_local", &c);
    }
    {
        let mut c = cert.clone();
        // Inject a syntactically valid, canonically sorted, but FALSE/unproved linear fact (`Local(1) <= -999999`).
        let forged_fact = LinearIneqClaim {
            terms: vec![ArithTerm {
                local: Local(1),
                coeff: 1,
            }],
            rhs: -999_999,
        };
        let facts = &mut c.functions[fi].invariants[inv_lin_idx].lin_facts;
        facts.push(forged_fact);
        facts.sort_by(|a, b| {
            let ta: Vec<(u32, i64)> = a.terms.iter().map(|t| (t.local.0, t.coeff)).collect();
            let tb: Vec<(u32, i64)> = b.terms.iter().map(|t| (t.local.0, t.coeff)).collect();
            ta.cmp(&tb).then(a.rhs.cmp(&b.rhs))
        });
        check_rejected_cert("inv_lin_facts_forged_unproved_fact", &c);
    }

    // 1g. Tampered `inv.loan_idx_fresh`: duplicate, wrong index local, unknown loan origin.
    {
        let mut c = cert.clone();
        let dup = c.functions[fi].invariants[inv_fresh_idx].loan_idx_fresh[0];
        c.functions[fi].invariants[inv_fresh_idx]
            .loan_idx_fresh
            .push(dup);
        check_rejected_cert("inv_loan_idx_fresh_duplicate", &c);
    }
    {
        let mut c = cert.clone();
        c.functions[fi].invariants[inv_fresh_idx].loan_idx_fresh[0].index = Local(0);
        check_rejected_cert("inv_loan_idx_fresh_wrong_index", &c);
    }
    {
        let mut c = cert.clone();
        c.functions[fi].invariants[inv_fresh_idx].loan_idx_fresh[0].loan = LoanOrigin::External;
        check_rejected_cert("inv_loan_idx_fresh_wrong_loan", &c);
    }

    // 2. Unreachable/unvisited block arith_cert MUST be rejected.
    {
        let mut mod_unreach = lowered.module.clone();
        let extra_block_id = BlockId::from_index(mod_unreach.functions[fi].body.blocks.len());
        mod_unreach.functions[fi]
            .body
            .blocks
            .push(zil_ir::body::Block {
                instructions: Vec::new(),
                terminator: zil_ir::body::Terminator::Unreachable,
                terminator_span: zil_base::Span::default(),
            });
        let mut c = cert.clone();
        c.functions[fi].arith_certs.push(BlockArithCert {
            block: extra_block_id,
            instruction: 0,
            goal: ArithGoal::Lt {
                left: Local(1),
                right: Local(3),
            },
            weights: vec![1],
        });
        assert!(
            check_module(mod_unreach, &c, CheckBudget { steps: 200_000 }).is_err(),
            "arith_cert targeting an unvisited block must be rejected"
        );
    }

    // 3. Forging a real `LoanOrigin::At(...)` `LoanIdxFreshClaim` after one diamond arm
    //    mutates the borrowed index local MUST be rejected specifically with `EdgeNotCovered`
    //    (not merely early `UnknownLoan` or `InvalidArithCert`).
    {
        let fresh_src = r#"
fn diamond_fresh_only(v: Vec<i64>~, flag: bool, i: i64, k: i64, j: i64) -> i64 {
    if 0 <= i && i < k && k <= j && j < v.len() {
        let a: i64~ = v.at_mut(i);
        let b: i64~ = v.at_mut(j);
        var bonus: i64 = 0;
        if flag {
            bonus = 1;
        } else {
            bonus = 2;
        }
        return a.* + b.* + bonus;
    }
    return 0;
}
"#;
        let fresh_lowered = lower_source("diamond_fresh_only.zil", fresh_src)
            .expect("diamond_fresh_only must lower");
        let fresh_cert = solve_module(&fresh_lowered.module, SolveBudget { steps: 200_000 })
            .expect("diamond_fresh_only must solve");
        let fresh_fi = fresh_lowered
            .module
            .functions
            .iter()
            .position(|f| f.name == "diamond_fresh_only")
            .expect("diamond_fresh_only function");
        let join_inv_idx = fresh_cert.functions[fresh_fi]
            .invariants
            .iter()
            .position(|inv| !inv.loan_idx_fresh.is_empty())
            .expect("diamond_fresh_only must carry a real-origin loan_idx_fresh invariant");
        let fresh_idx_local =
            fresh_cert.functions[fresh_fi].invariants[join_inv_idx].loan_idx_fresh[0].index;

        // First strip both `lin_facts` and `neq` from the join invariant (leaving `loan_idx_fresh`
        // and non-arithmetic/non-neq claims). The unmodified IR MUST still pass `check_module`,
        // proving neither `lin_facts` nor `neq` on the join invariant causes the rejection below.
        let mut stripped_cert = fresh_cert.clone();
        stripped_cert.functions[fresh_fi].invariants[join_inv_idx]
            .lin_facts
            .clear();
        stripped_cert.functions[fresh_fi].invariants[join_inv_idx]
            .neq
            .clear();
        check_module(
            fresh_lowered.module.clone(),
            &stripped_cert,
            CheckBudget { steps: 200_000 },
        )
        .expect(
            "unmodified diamond_fresh_only with empty join lin_facts and neq must still verify",
        );

        // Now redirect `bonus = 1` inside the `if flag` arm to write `fresh_idx_local`,
        // invalidating `loan_idx_fresh` on that arm while keeping the honest certificate's
        // real `LoanOrigin::At(...)` claim on the diamond join invariant.
        let mut mutated_mod = fresh_lowered.module.clone();
        let mut mutated_any = false;
        for blk in &mut mutated_mod.functions[fresh_fi].body.blocks {
            for inst in &mut blk.instructions {
                if let zil_ir::body::InstructionKind::Assign {
                    dest,
                    value:
                        zil_ir::body::Rvalue::Use(zil_ir::body::Operand::Const(
                            zil_ir::body::ConstValue::Int {
                                ty: zil_ir::body::IntTy::I64,
                                bits: 1,
                            },
                        )),
                } = &mut inst.kind
                    && dest.projections.is_empty()
                {
                    *dest = zil_ir::body::Place::local(fresh_idx_local);
                    mutated_any = true;
                    break;
                }
            }
            if mutated_any {
                break;
            }
        }
        assert!(
            mutated_any,
            "expected to find `bonus = 1` arm to mutate index local"
        );
        let err = check_module(
            mutated_mod.clone(),
            &stripped_cert,
            CheckBudget { steps: 200_000 },
        )
        .expect_err("forged real-origin loan_idx_fresh after index mutation must be rejected");
        assert!(
            matches!(err.kind, CheckErrorKind::EdgeNotCovered { .. }),
            "expected EdgeNotCovered on forged real-origin loan_idx_fresh, got {:?}",
            err
        );

        // Causal control: clearing `loan_idx_fresh` on the join invariant makes `mutated_mod`
        // verify cleanly, proving `loan_idx_fresh.covers` alone triggered `EdgeNotCovered`.
        let mut no_fresh_cert = stripped_cert.clone();
        no_fresh_cert.functions[fresh_fi].invariants[join_inv_idx]
            .loan_idx_fresh
            .clear();
        check_module(mutated_mod, &no_fresh_cert, CheckBudget { steps: 200_000 }).expect(
            "mutated diamond_fresh_only must verify once forged join loan_idx_fresh is removed",
        );
    }

    // 4. Stale wire version 10 MUST be rejected by `decode_certificate`.
    {
        let mut stale_wire = encode_certificate(&cert);
        assert_eq!(WIRE_VERSION, 11);
        // Header is 4-byte magic (`ZILC`) + 4-byte little-endian version.
        assert_eq!(u32::from_le_bytes(stale_wire[4..8].try_into().unwrap()), 11);
        stale_wire[4..8].copy_from_slice(&10u32.to_le_bytes());
        assert!(
            decode_certificate(&stale_wire).is_err(),
            "stale wire version 10 certificate must be rejected"
        );
    }
}
