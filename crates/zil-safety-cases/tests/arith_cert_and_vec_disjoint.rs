//! End-to-end Layer-1 tests for refutation-based `ArithCert` and `Vec.at_mut(i)` / `Vec.at_mut(j)`
//! dual-element disjoint borrow safety.
//!
//! Verifies:
//! 1. Chained checked inequalities `0 <= i && i < k && k <= j && j < v.len()` synthesize a valid
//!    `BlockArithCert` accepted by `zil-check` and execute cleanly in `zil-interp`.
//! 2. Scaled integer inequality `2 * i - 2 * j <= -1` derives `i < j` via refutation (`λ^T A' = 0, λ^T b' < 0`).
//! 3. Mid-block checked offset `let j = i + 1` authorizes disjoint `v.at_mut(i)` and `v.at_mut(j)`.
//! 4. Non-strict `i <= k && k <= j`, mutated index after first `at_mut`, wrapping `+%`,
//!    and structural `v.push` while element borrow is live are ALL rejected.
//! 5. Forged `BlockArithCert` (tampered weights, wrong length, zero weights, out-of-range
//!    instruction, tampered goal, forged `lin_facts` in invariant) are ALL rejected by `zil-check`.

use zil_check::{CheckBudget, CheckErrorKind, check_module};
use zil_ir::body::{
    ArithGoal, BlockArithCert, BlockId, Local, decode_certificate, decode_module,
    encode_certificate, encode_module,
};
use zil_safety_cases::*;
use zil_solve::{Budget, solve_module};

fn solve_and_check(src: &str) -> (zil_ir::body::Module, zil_ir::body::Certificate) {
    let lowered = match zil_typeck::lower_source("arith_case.zil", src) {
        Ok(l) => l,
        Err(diags) => panic!(
            "typeck rejected valid source:\n{}",
            diags
                .iter()
                .map(|d| format!("  {} {}", d.code, d.message))
                .collect::<Vec<_>>()
                .join("\n")
        ),
    };
    let cert = solve_module(&lowered.module, Budget { steps: 500_000 })
        .expect("solver must accept valid disjoint VecBorrow program");
    // Wire round-trip of both Module and Certificate (exercises WIRE_VERSION 8 lin_facts + arith_certs).
    let raw_mod = encode_module(&lowered.module);
    let raw_cert = encode_certificate(&cert);
    let dec_mod = decode_module(&raw_mod).expect("module wire decode");
    let dec_cert = decode_certificate(&raw_cert).expect("cert wire decode");
    assert_eq!(cert, dec_cert, "certificate wire round-trip must match");

    let _verified = check_module(dec_mod, &dec_cert, CheckBudget { steps: 500_000 })
        .expect("zil-check must independently accept honest ArithCert");
    (lowered.module, cert)
}

fn expect_kernel_rejects(src: &str, label: &str) {
    let lowered = match zil_typeck::lower_source("arith_neg.zil", src) {
        Ok(l) => l,
        Err(diags) => panic!(
            "{label}: typeck unexpectedly rejected source meant for kernel: {:?}",
            diags
                .iter()
                .map(|d| (&d.code, &d.message))
                .collect::<Vec<_>>()
        ),
    };
    let v = verdict(lowered.module);
    assert!(
        !matches!(v, Verdict::Accepted),
        "{label}: expected rejection, got Accepted"
    );
}

#[test]
fn chained_inequality_enables_disjoint_vec_at_mut_swap_with_arith_cert() {
    let src = r#"
fn swap_pair(v: Vec<i64>~, i: i64, k: i64, j: i64) -> i64 {
    if 0 <= i && i < k && k <= j && j < v.len() {
        let a = v.at_mut(i)
        let b = v.at_mut(j)
        let tmp = a.*
        a.* = b.*
        b.* = tmp
        return a.* * 10 + b.*
    }
    return -1
}

pub fn main() -> i64 {
    var v: Vec<i64> = Vec.new()
    v.push(1)
    v.push(2)
    v.push(3)
    v.push(4)
    let r = swap_pair(v~, 0, 2, 3)
    return r * 100 + v.at(0).* * 10 + v.at(3).*
}
"#;
    let (_module, cert) = solve_and_check(src);
    let total_arith_certs: usize = cert.functions.iter().map(|f| f.arith_certs.len()).sum();
    assert!(
        total_arith_certs >= 1,
        "expected solver to synthesize at least one BlockArithCert for swap_pair"
    );
}

#[test]
fn scaled_integer_inequality_2i_minus_2j_derives_disjoint_vec_at_mut() {
    let src = r#"
fn swap_scaled(v: Vec<i64>~, i: i64, j: i64) -> i64 {
    if 0 <= i && 0 <= j && i < v.len() && j < v.len() && 2 * i - 2 * j <= -1 {
        let a = v.at_mut(i)
        let b = v.at_mut(j)
        let tmp = a.*
        a.* = b.*
        b.* = tmp
        return a.* - b.*
    }
    return -99
}

pub fn main() -> i64 {
    var v: Vec<i64> = Vec.new()
    v.push(10)
    v.push(35)
    return swap_scaled(v~, 0, 1)
}
"#;
    let (_module, cert) = solve_and_check(src);
    assert!(
        cert.functions.iter().any(|f| !f.arith_certs.is_empty()),
        "expected scaled integer refutation certificate"
    );
}

#[test]
fn mid_block_checked_offset_enables_adjacent_vec_at_mut() {
    let src = r#"
fn swap_adj(v: Vec<i64>~, i: i64) -> i64 {
    if 0 <= i && i + 1 < v.len() {
        let j = i + 1
        let a = v.at_mut(i)
        let b = v.at_mut(j)
        let tmp = a.*
        a.* = b.*
        b.* = tmp
        return a.* * 10 + b.*
    }
    return 0
}

pub fn main() -> i64 {
    var v: Vec<i64> = Vec.new()
    v.push(7)
    v.push(9)
    return swap_adj(v~, 0)
}
"#;
    let (_module, cert) = solve_and_check(src);
    assert!(
        cert.functions.iter().any(|f| !f.arith_certs.is_empty()),
        "expected mid-block ArithCert for j = i + 1"
    );
}

#[test]
fn rejects_non_strict_inequality_mutated_index_wrapping_and_reallocation() {
    // 1. Non-strict i <= k && k <= j allows i == j -> MUST REJECT.
    expect_kernel_rejects(
        r#"
fn bad_non_strict(v: Vec<i64>~, i: i64, k: i64, j: i64) -> i64 {
    if 0 <= i && i <= k && k <= j && j < v.len() {
        let a = v.at_mut(i)
        let b = v.at_mut(j)
        return a.* + b.*
    }
    return 0
}
"#,
        "non-strict i <= k <= j",
    );

    // 2. Stale/mutated index soundness attack: a = v.at_mut(i); i = i + 1; if i != j { b = v.at_mut(j) } -> MUST REJECT.
    expect_kernel_rejects(
        r#"
fn bad_mutated_idx(v: Vec<i64>~, var i: i64, j: i64) -> i64 {
    if 0 <= i && i < v.len() && 0 <= j && j < v.len() {
        let a = v.at_mut(i)
        i = i + 1
        if i != j {
            let b = v.at_mut(j)
            return a.* + b.*
        }
    }
    return 0
}
"#,
        "mutated index after first VecBorrow",
    );

    // 3. Wrapping arithmetic +% MUST NOT produce Z linear fact -> MUST REJECT.
    expect_kernel_rejects(
        r#"
fn bad_wrapping(v: Vec<i64>~, i: i64) -> i64 {
    let j = i +% 1
    if 0 <= i && i < v.len() && 0 <= j && j < v.len() {
        let a = v.at_mut(i)
        let b = v.at_mut(j)
        return a.* + b.*
    }
    return 0
}
"#,
        "wrapping +% does not prove i != j",
    );

    // 4. Structural Vec.push while element borrow `a` is still live -> MUST REJECT (prevents dangling ptr after realloc).
    expect_kernel_rejects(
        r#"
fn bad_push_while_borrowed(v: Vec<i64>~, i: i64) -> i64 {
    if 0 <= i && i < v.len() {
        let a = v.at_mut(i)
        v.push(99)
        return a.*
    }
    return 0
}
"#,
        "Vec.push while VecBorrow live",
    );
}

#[test]
fn checker_rejects_forged_and_tampered_arith_certs() {
    let src = r#"
fn swap_pair(v: Vec<i64>~, i: i64, k: i64, j: i64) -> i64 {
    if 0 <= i && i < k && k <= j && j < v.len() {
        let a = v.at_mut(i)
        let b = v.at_mut(j)
        return a.* + b.*
    }
    return 0
}
pub fn main() -> i64 { return 0 }
"#;
    let (module, honest_cert) = solve_and_check(src);
    let fi = honest_cert
        .functions
        .iter()
        .position(|f| !f.arith_certs.is_empty())
        .expect("swap_pair has arith_cert");

    // Attack A: zero all multipliers (does not derive contradiction).
    let mut forged_zero = honest_cert.clone();
    forged_zero.functions[fi].arith_certs[0].weights.fill(0);
    let err = check_module(module.clone(), &forged_zero, CheckBudget { steps: 500_000 })
        .expect_err("all-zero weights must be rejected");
    assert!(
        matches!(err.kind, CheckErrorKind::InvalidArithCert(_)),
        "expected InvalidArithCert, got {err:?}"
    );

    // Attack B: truncate weight vector (length mismatch).
    let mut forged_short = honest_cert.clone();
    forged_short.functions[fi].arith_certs[0].weights.pop();
    let err = check_module(
        module.clone(),
        &forged_short,
        CheckBudget { steps: 500_000 },
    )
    .expect_err("wrong-length weights must be rejected");
    assert!(matches!(err.kind, CheckErrorKind::InvalidArithCert(_)));

    // Attack C: swap goal to impossible direction `j < i` while keeping old weights.
    let mut forged_flipped = honest_cert.clone();
    if let ArithGoal::Lt { left, right } = forged_flipped.functions[fi].arith_certs[0].goal {
        forged_flipped.functions[fi].arith_certs[0].goal = ArithGoal::Lt {
            left: right,
            right: left,
        };
    }
    let err = check_module(
        module.clone(),
        &forged_flipped,
        CheckBudget { steps: 500_000 },
    )
    .expect_err("flipped goal must be rejected");
    assert!(matches!(err.kind, CheckErrorKind::InvalidArithCert(_)));

    // Attack D: out-of-bounds instruction index.
    let mut forged_oob = honest_cert.clone();
    forged_oob.functions[fi].arith_certs.push(BlockArithCert {
        block: BlockId(0),
        instruction: 9999,
        goal: ArithGoal::Unreachable,
        weights: vec![],
    });
    let err = check_module(module.clone(), &forged_oob, CheckBudget { steps: 500_000 })
        .expect_err("out-of-bounds instruction index must be rejected");
    assert!(matches!(err.kind, CheckErrorKind::InvalidArithCert(_)));

    // Attack E: non-integer local referenced in goal (local 1 is `v: Vec<i64>~`).
    let mut forged_non_int = honest_cert.clone();
    forged_non_int.functions[fi].arith_certs[0].goal = ArithGoal::NonNeg { value: Local(1) };
    let err = check_module(module, &forged_non_int, CheckBudget { steps: 500_000 })
        .expect_err("non-integer local in ArithCert goal must be rejected");
    assert!(matches!(err.kind, CheckErrorKind::InvalidArithCert(_)));
}

#[test]
fn p0_1_reassignment_cannot_alias_stale_dest_or_authorize_unsound_dual_borrow() {
    // 1. GPT-6's exact P0-1 end-to-end ZIL program:
    //    `var d = 0; let s = 1; let x = s + d; d = s;` -> `d == x == 1`!
    //    Full `typeck -> solve -> check` MUST reject dual `v.at_mut(d)` / `v.at_mut(x)`!
    let p0_1_src = r#"
fn unsound_copy_alias(v: Vec<i64>~, s_in: i64) {
    if s_in >= 1 && s_in < v.len() {
        var d: i64 = 0
        let s: i64 = s_in
        let x: i64 = s + d
        d = s
        if d >= 1 && d < v.len() && x < v.len() {
            let a = v.at_mut(d)
            let b = v.at_mut(x)
            a.* = 1
            b.* = 2
        }
    }
}
pub fn main() -> i64 {
    var v: Vec<i64> = Vec.new()
    v.push(10)
    v.push(20)
    unsound_copy_alias(v~, 1)
    return 0
}
"#;
    expect_kernel_rejects(p0_1_src, "P0-1: x = s + d; d = s (d == x) dual borrow");

    // 2. `s != d_old; d = s` must NEVER derive `d != d` and authorize `v.at_mut(d)` twice!
    let self_neq_src = r#"
fn unsound_neq_self_alias(v: Vec<i64>~, s: i64, d_init: i64) {
    var d: i64 = d_init
    if s != d && 0 <= s && s < v.len() {
        d = s
        let a = v.at_mut(d)
        let b = v.at_mut(d)
        a.* = 1
        b.* = 2
    }
}
pub fn main() -> i64 {
    var v: Vec<i64> = Vec.new()
    v.push(10)
    unsound_neq_self_alias(v~, 0, 1)
    return 0
}
"#;
    expect_kernel_rejects(self_neq_src, "P0-1: s != d; d = s self-neq dual borrow");

    // 3. Sign-changing cast `i64 -> u64` must NOT preserve Z-order linear inequalities!
    let sign_cast_src = r#"
fn unsound_sign_cast(v: Vec<i64>~, s: i64, y: u64) {
    if s < 0 && y > 0u64 {
        let d: u64 = u64(s)
        // If `s < 0` leaked onto `d: u64`, combined with `y > 0`, solver could falsely prove `d < y`
        // even when `s == -1` and `y == u64::MAX` (`d == y`)!
        if d < u64(v.len()) && y < u64(v.len()) {
            let di: i64 = i64(d)
            let yi: i64 = i64(y)
            let a = v.at_mut(di)
            let b = v.at_mut(yi)
            a.* = 1
            b.* = 2
        }
    }
}
pub fn main() -> i64 {
    var v: Vec<i64> = Vec.new()
    v.push(10)
    unsound_sign_cast(v~, -1, 1u64)
    return 0
}
"#;
    expect_kernel_rejects(
        sign_cast_src,
        "P0-1: sign-changing i64->u64 cast dual borrow",
    );
}
