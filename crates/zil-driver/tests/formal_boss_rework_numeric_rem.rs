#![cfg(feature = "formal")]

//! Boss Rework Stream 1 regression & soundness suite:
//! - P0 Signed `Rem` (`MIN % -1 == 0` is normal, NEVER traps; `rem-literal`, `rem-guard`,
//!   `rem-control`, `rem-sentinel`, `rem-narrow`, `rem-dynamic`, `rem-safe`, `rem-right`, `rem-true`)
//! - P1 Float-to-Int integrality & half-open range (`cast-frac`, `cast-nfrac`, `cast-int`)
//! - P1 Exact fixed-width bitwise & shift value semantics (`shift-correct`, `bitand-correct`,
//!   `shr-neg-correct`) + over-approximated `CandidateCounterexample`
//! - P1 Accurate verdict classification (`ProofCheckRejected` / `SolverError` -> `Incomplete`,
//!   `CandidateCounterexample` -> `CandidateCounterexample`, NEVER false `Refuted`)
//! - P1 Item 02 (`QF_NIA` logic selection + `req-ok`: `requires x != 0; ensures x / x == 1`)
//! - P1 Item 07 (`vacuous_normal_exit` disclosure on `i32::MAX + 1`)
//! - P1 Zero-risk structural `no_trap` (`ProvedKernel` + explicit `structural-ir-scan` `ProofRecord`)
//! - P1 Item 13 (`alethe_certificate_bytes` and `alethe_replay_ms` metrics)
//! - Cache version bump (`PROOF_ENCODER_VERSION >= 2`, `PROOF_SEMANTIC_VERSION >= 2`)

use zil_driver::{
    FailureKind, ObligationStatus, ProveCliOptions, ProveOptions, ProveVerdict, SmtSolver,
    prove_path, prove_source,
};
use zil_prove::{
    FailureRecord, PROOF_ENCODER_VERSION, PROOF_SEMANTIC_VERSION, ProofPolicy, SmtVc, TrustLedger,
    VerificationLevel,
};

fn opts_z3() -> ProveCliOptions {
    ProveCliOptions {
        prove: ProveOptions {
            solver: SmtSolver::Z3,
            strict: false,
            policy: Some(ProofPolicy::Smt),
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
            policy: Some(ProofPolicy::StrictHybrid),
            ..ProveOptions::default()
        },
        ..ProveCliOptions::default()
    }
}

// ============================================================================
// P0: Signed `Rem` (`MIN % -1 == 0` is NORMAL; ONLY `rhs == 0` traps!)
// ============================================================================

#[test]
fn p0_signed_rem_counterexamples_refuted_and_safe_cases_proved() {
    // 1. `rem-literal`: `(-2147483648i32) % (-1i32)` is NORMAL (== 0), so `ensures false` MUST be Refuted!
    let rem_literal_src = r#"
pub fn rem_literal() -> i32 {
    return (-2147483648i32) % (-1i32);
}
pub fn main() -> i64 { return 0; }
"#;
    for (tag, opts) in [("z3", opts_z3()), ("cvc5_strict", opts_cvc5_strict())] {
        let rep = prove_source(
            &format!("boss_rem_literal_{tag}"),
            rem_literal_src,
            Some("#spec rem_literal { ensures false }"),
            &opts,
        );
        let p = rep
            .proved
            .as_ref()
            .unwrap_or_else(|| panic!("{tag} diags={:?}", rep.diagnostics));
        assert_eq!(
            p.policy_verdict(),
            ProveVerdict::Refuted,
            "rem-literal ({tag}) MUST be Refuted (NEVER Proved)! failures={:?}",
            p.trust_ledger.failures
        );
    }

    // 2. `rem-guard`: `if x == -2147483648 { let r = x % -1; return 7; } return 42;` MUST refute `result == 42`!
    let rem_guard_src = r#"
pub fn rem_guard(x: i32) -> i32 {
    if x == -2147483648i32 {
        let r: i32 = x % (-1i32);
        return 7i32;
    }
    return 42i32;
}
pub fn main() -> i64 { return 0; }
"#;
    for (tag, opts) in [("z3", opts_z3()), ("cvc5_strict", opts_cvc5_strict())] {
        let rep = prove_source(
            &format!("boss_rem_guard_{tag}"),
            rem_guard_src,
            Some("#spec rem_guard { ensures result == 42 }"),
            &opts,
        );
        let p = rep
            .proved
            .as_ref()
            .unwrap_or_else(|| panic!("{tag} diags={:?}", rep.diagnostics));
        assert_eq!(
            p.policy_verdict(),
            ProveVerdict::Refuted,
            "rem-guard ({tag}) MUST be Refuted! failures={:?}",
            p.trust_ledger.failures
        );
    }

    // 3. `rem-control`, `rem-sentinel`, `rem-narrow`, `rem-dynamic` MUST all refute (NEVER prove)!
    let negative_cases: &[(&str, &str, &str)] = &[
        (
            "rem_control",
            r#"
pub fn rem_control(x: i32) -> i32 {
    if x == -2147483648i32 {
        return 7i32;
    }
    return 42i32;
}
pub fn main() -> i64 { return 0; }
"#,
            "#spec rem_control { ensures result == 42 }",
        ),
        (
            "rem_sentinel",
            r#"
pub fn rem_sentinel(x: i32) -> i32 {
    let r: i32 = x % (-1i32);
    if x == -2147483648i32 {
        return r + 1i32;
    }
    return 0i32;
}
pub fn main() -> i64 { return 0; }
"#,
            "#spec rem_sentinel { ensures result == 0 }",
        ),
        (
            "rem_narrow",
            r#"
pub fn rem_narrow(x: i8) -> i8 {
    if x == -128i8 {
        let r: i8 = x % (-1i8);
        return 5i8;
    }
    return 1i8;
}
pub fn main() -> i64 { return 0; }
"#,
            "#spec rem_narrow { ensures result == 1 }",
        ),
        (
            "rem_dynamic",
            r#"
pub fn rem_dynamic(x: i32, y: i32) -> i32 {
    if x == -2147483648i32 && y == -1i32 {
        let r: i32 = x % y;
        return 7i32;
    }
    return 42i32;
}
pub fn main() -> i64 { return 0; }
"#,
            "#spec rem_dynamic { ensures result == 42 }",
        ),
    ];

    for (name, src, spec) in negative_cases {
        for (tag, opts) in [("z3", opts_z3()), ("cvc5_strict", opts_cvc5_strict())] {
            let rep = prove_source(&format!("boss_{name}_{tag}"), src, Some(spec), &opts);
            let p = rep
                .proved
                .as_ref()
                .unwrap_or_else(|| panic!("{name}/{tag} diags={:?}", rep.diagnostics));
            assert_eq!(
                p.policy_verdict(),
                ProveVerdict::Refuted,
                "{name} ({tag}) MUST be Refuted (NEVER Proved)! failures={:?}",
                p.trust_ledger.failures
            );
        }
    }

    // 4. Positive controls: `rem-safe`, `rem-right`, `rem-true` MUST all PROVE under cvc5 --strict!
    let positive_cases: &[(&str, &str, &str)] = &[
        (
            "rem_safe",
            r#"
pub fn rem_safe(x: i32, y: i32) -> i32 {
    return x % y;
}
pub fn main() -> i64 { return 0; }
"#,
            "#spec rem_safe { requires y != 0\n no_trap }",
        ),
        (
            "rem_right",
            r#"
pub fn rem_right() -> i32 {
    return (-2147483648i32) % (-1i32);
}
pub fn main() -> i64 { return 0; }
"#,
            "#spec rem_right { no_trap\n ensures result == 0 }",
        ),
        (
            "rem_true",
            r#"
pub fn rem_true(x: i32) -> i32 {
    return x % (-1i32);
}
pub fn main() -> i64 { return 0; }
"#,
            "#spec rem_true { no_trap\n ensures result == 0 }",
        ),
    ];

    for (name, src, spec) in positive_cases {
        let rep = prove_source(
            &format!("boss_{name}_strict"),
            src,
            Some(spec),
            &opts_cvc5_strict(),
        );
        let p = rep
            .proved
            .as_ref()
            .unwrap_or_else(|| panic!("{name} diags={:?}", rep.diagnostics));
        assert_eq!(
            p.policy_verdict(),
            ProveVerdict::Proved,
            "{name} MUST prove under cvc5 --strict! failures={:?}, obs={:?}",
            p.trust_ledger.failures,
            p.trust_ledger.obligations
        );
    }

    // 5. Contrast control: signed `Div` (`MIN / -1`) STILL traps and MUST fail `no_trap`!
    let div_min_src = r#"
pub fn div_min() -> i32 {
    return (-2147483648i32) / (-1i32);
}
pub fn main() -> i64 { return 0; }
"#;
    let rep_div = prove_source(
        "boss_div_min_traps",
        div_min_src,
        Some("#spec div_min { no_trap }"),
        &opts_cvc5_strict(),
    );
    let p_div = rep_div.proved.as_ref().expect("proved");
    assert_eq!(
        p_div.policy_verdict(),
        ProveVerdict::Refuted,
        "signed i32::MIN / -1 MUST still fail no_trap!"
    );
}

// ============================================================================
// P1: Float-to-Int Integrality & Half-Open Range (`cast-frac`, `cast-nfrac`, `cast-int`)
// ============================================================================

#[test]
fn p1_float_to_int_integrality_and_range_checked_on_z3_and_cvc5() {
    let src = r#"
pub fn cast_frac() -> i32 {
    let x: f64 = 1.5f64;
    return x :> i32;
}

pub fn cast_nfrac() -> i32 {
    let x: f64 = -1.5f64;
    return x :> i32;
}

pub fn cast_sym_fp_frac(x: f64) -> i32 {
    if x == 1.5f64 {
        return x :> i32;
    }
    return 0i32;
}

pub fn cast_sym_fp_nfrac(x: f64) -> i32 {
    if x == -1.5f64 {
        return x :> i32;
    }
    return 0i32;
}

pub fn cast_sym(x: f64) -> i32 {
    return x :> i32;
}

pub fn cast_int() -> i32 {
    let x: f64 = 1.0f64;
    return x :> i32;
}

pub fn cast_oob_hi() -> i32 {
    let x: f64 = 2147483648.0f64;
    return x :> i32;
}

pub fn cast_min_ok() -> i32 {
    let x: f64 = -2147483648.0f64;
    return x :> i32;
}

pub fn main() -> i64 { return 0; }
"#;

    // Fractional casts (concrete AND symbolic pure-FP) MUST be Refuted under BOTH Z3 AND cvc5 --strict!
    for (name, spec) in [
        ("cast_frac", "#spec cast_frac { no_trap }"),
        ("cast_nfrac", "#spec cast_nfrac { no_trap }"),
        ("cast_sym_fp_frac", "#spec cast_sym_fp_frac { no_trap }"),
        ("cast_sym_fp_nfrac", "#spec cast_sym_fp_nfrac { no_trap }"),
        (
            "cast_sym_unconstrained",
            "#spec cast_sym { requires x == x\n no_trap }",
        ),
        ("cast_oob_hi", "#spec cast_oob_hi { no_trap }"),
    ] {
        for (tag, opts) in [("z3", opts_z3()), ("cvc5_strict", opts_cvc5_strict())] {
            let rep = prove_source(&format!("boss_{name}_{tag}"), src, Some(spec), &opts);
            let p = rep
                .proved
                .as_ref()
                .unwrap_or_else(|| panic!("{name}/{tag} diags={:?}", rep.diagnostics));
            assert_eq!(
                p.policy_verdict(),
                ProveVerdict::Refuted,
                "{name} ({tag}) MUST be Refuted (NEVER Proved)! failures={:?}",
                p.trust_ledger.failures
            );
        }
    }

    // Exact integer float casts (`1.0f64`, `-2147483648.0f64`) MUST prove on BOTH Z3 and cvc5 --strict!
    for (name, spec) in [
        (
            "cast_int",
            "#spec cast_int { no_trap\n ensures result == 1 }",
        ),
        (
            "cast_min_ok",
            "#spec cast_min_ok { no_trap\n ensures result == -2147483648 }",
        ),
    ] {
        for (tag, opts) in [("z3", opts_z3()), ("cvc5_strict", opts_cvc5_strict())] {
            let rep = prove_source(&format!("boss_{name}_{tag}"), src, Some(spec), &opts);
            let p = rep
                .proved
                .as_ref()
                .unwrap_or_else(|| panic!("{name}/{tag} diags={:?}", rep.diagnostics));
            assert_eq!(
                p.policy_verdict(),
                ProveVerdict::Proved,
                "{name} ({tag}) MUST prove! failures={:?}",
                p.trust_ledger.failures
            );
        }
    }
}

// ============================================================================
// P1: Exact Fixed-Width Bitwise & Shift Value Semantics + CandidateCounterexample
// ============================================================================

#[test]
fn p1_exact_bitwise_and_shift_semantics_and_overapprox_candidate_verdict() {
    let src = r#"
pub fn shift_correct(x: i32) -> i32 {
    return 1i32 << x;
}

pub fn bitand_correct() -> i32 {
    return 3i32 & 1i32;
}

pub fn shr_neg_correct() -> i32 {
    return (-7i32) >> 2i32;
}

pub fn mask_pow2(x: i32) -> i32 {
    return x & 7i32;
}

pub fn sym_bitand(a: i32, b: i32) -> i32 {
    return a & b;
}

pub fn main() -> i64 { return 0; }
"#;

    // 1. Exact cases MUST all prove cleanly under cvc5 --strict + Alethe!
    for (name, spec) in [
        (
            "shift_correct",
            "#spec shift_correct { requires x == 1\n no_trap\n ensures result == 2 }",
        ),
        (
            "shift_range",
            "#spec shift_correct { requires x >= 0 && x <= 3\n no_trap\n ensures result >= 1 && result <= 8 }",
        ),
        (
            "bitand_correct",
            "#spec bitand_correct { ensures result == 1 }",
        ),
        (
            "shr_neg_correct",
            "#spec shr_neg_correct { no_trap\n ensures result == -2 }",
        ),
        (
            "mask_pow2",
            "#spec mask_pow2 { requires x == 19\n ensures result == 3 }",
        ),
    ] {
        let rep = prove_source(
            &format!("boss_{name}_strict"),
            src,
            Some(spec),
            &opts_cvc5_strict(),
        );
        let p = rep
            .proved
            .as_ref()
            .unwrap_or_else(|| panic!("{name} diags={:?}", rep.diagnostics));
        assert_eq!(
            p.policy_verdict(),
            ProveVerdict::Proved,
            "{name} MUST prove under cvc5 --strict! failures={:?}",
            p.trust_ledger.failures
        );
    }

    // 2. Truly symbolic general `a & b`: havoced -> SAT model MUST produce
    //    `ProveVerdict::CandidateCounterexample` (NEVER false concrete `Refuted`)!
    let rep_sym = prove_source(
        "boss_sym_bitand_candidate",
        src,
        Some("#spec sym_bitand { ensures result == 0 }"),
        &opts_cvc5_strict(),
    );
    let p_sym = rep_sym
        .proved
        .as_ref()
        .unwrap_or_else(|| panic!("diags={:?}", rep_sym.diagnostics));
    assert_eq!(
        p_sym.policy_verdict(),
        ProveVerdict::CandidateCounterexample,
        "over-approximated symbolic `a & b` SAT MUST yield CandidateCounterexample, NEVER Refuted! failures={:?}",
        p_sym.trust_ledger.failures
    );
    assert!(
        p_sym
            .trust_ledger
            .failures
            .iter()
            .all(|f| f.kind == FailureKind::CandidateCounterexample),
        "failure kind must be CandidateCounterexample: {:?}",
        p_sym.trust_ledger.failures
    );
}

// ============================================================================
// P1: Item 02 (`QF_NIA` logic selection & `req-ok`: `requires x != 0; ensures x / x == 1`)
// ============================================================================

#[test]
fn p1_item02_qf_nia_logic_and_req_ok_div_self() {
    let src = r#"
pub fn req_ok_body(x: i32) -> i32 {
    return x / x;
}

pub fn req_ok_id(x: i32) -> i32 {
    return x;
}

pub fn main() -> i64 { return 0; }
"#;

    // 1. Both body `return x / x` and spec `ensures x / x == 1` with `requires x != 0` MUST PROVE!
    for (name, spec) in [
        (
            "req_ok_spec",
            "#spec req_ok_id { requires x != 0\n ensures x / x == 1 }",
        ),
        (
            "req_ok_body",
            "#spec req_ok_body { requires x != 0\n ensures result == 1 }",
        ),
    ] {
        for (tag, opts) in [("z3", opts_z3()), ("cvc5_strict", opts_cvc5_strict())] {
            let rep = prove_source(&format!("boss_{name}_{tag}"), src, Some(spec), &opts);
            let p = rep
                .proved
                .as_ref()
                .unwrap_or_else(|| panic!("{name}/{tag} diags={:?}", rep.diagnostics));
            assert_eq!(
                p.policy_verdict(),
                ProveVerdict::Proved,
                "{name} ({tag}) MUST prove! failures={:?}",
                p.trust_ledger.failures
            );
        }
    }

    // 2. Unit check: `SmtVc::effective_logic()` upgrades `QF_LIA` -> `QF_NIA` on non-constant
    //    `(div a b)` / `(mod a b)` / `(* a b)`, while keeping linear `(* x 2)` and `(div x 4)` in `QF_LIA`.
    let nia_div = SmtVc {
        name: "nia_div".to_owned(),
        logic: "QF_LIA".to_owned(),
        declarations: vec![
            "(declare-const x Int)".to_owned(),
            "(declare-const y Int)".to_owned(),
        ],
        hypotheses: vec!["(not (= y 0))".to_owned()],
        conclusion: "(= (div x y) 1)".to_owned(),
        allow_vacuous: false,
    };
    assert_eq!(nia_div.effective_logic(), "QF_NIA");

    let lia_const_div = SmtVc {
        name: "lia_const_div".to_owned(),
        logic: "QF_LIA".to_owned(),
        declarations: vec!["(declare-const x Int)".to_owned()],
        hypotheses: vec![],
        conclusion: "(= (div x 4) (* 2 x))".to_owned(),
        allow_vacuous: false,
    };
    assert_eq!(lia_const_div.effective_logic(), "QF_LIA");
}

// ============================================================================
// P1: Item 07 (Vacuous Normal Exit Disclosure) & Zero-Risk Structural `no_trap`
// ============================================================================

#[test]
fn p1_item07_vacuous_normal_exit_and_zero_risk_structural_no_trap() {
    let src = r#"
pub fn always_overflow() -> i32 {
    let m: i32 = 2147483647i32;
    return m + 1i32;
}

pub fn safe_inc(x: i32) -> i32 {
    return x + 1i32;
}

pub fn id_fn(x: i32) -> i32 {
    return x;
}

pub fn main() -> i64 { return 0; }
"#;

    // 1. Item 07: `i32::MAX + 1` with `ensures result <= 2147483647` MUST explicitly set
    //    `vacuous_normal_exit == true` and disclose it in detail & JSON!
    let rep_vac = prove_source(
        "boss_07_post",
        src,
        Some("#spec always_overflow { ensures result <= 2147483647 }"),
        &opts_cvc5_strict(),
    );
    let p_vac = rep_vac
        .proved
        .as_ref()
        .unwrap_or_else(|| panic!("diags={:?}", rep_vac.diagnostics));
    assert_eq!(p_vac.policy_verdict(), ProveVerdict::Proved);
    let ens_ob = p_vac
        .trust_ledger
        .obligations
        .iter()
        .find(|o| o.name.contains("always_overflow") && o.name.contains("ensures"))
        .expect("ensures obligation present");
    assert!(
        ens_ob.vacuous_normal_exit,
        "07-post MUST set vacuous_normal_exit=true: {ens_ob:?}"
    );
    assert!(
        ens_ob.detail.contains("no reachable normal return path"),
        "07-post detail must disclose vacuous normal exit: {}",
        ens_ob.detail
    );
    let json = p_vac
        .trust_ledger
        .to_json(&p_vac.metrics, p_vac.level, p_vac.strict);
    assert!(
        json.contains("\"vacuous_normal_exit\":true"),
        "ledger JSON must disclose vacuous_normal_exit=true"
    );

    // 2. Non-vacuous control: `safe_inc` with `requires x < 100` has `vacuous_normal_exit == false`.
    let rep_ok = prove_source(
        "boss_07_non_vacuous",
        src,
        Some("#spec safe_inc { requires x < 100\n ensures result == x + 1 }"),
        &opts_cvc5_strict(),
    );
    let p_ok = rep_ok.proved.as_ref().expect("proved");
    assert_eq!(p_ok.policy_verdict(), ProveVerdict::Proved);
    assert!(
        p_ok.trust_ledger
            .obligations
            .iter()
            .all(|o| !o.vacuous_normal_exit),
        "reachable normal return must NOT set vacuous_normal_exit: {:?}",
        p_ok.trust_ledger.obligations
    );
    assert!(
        p_ok.metrics.alethe_certificate_bytes > 0,
        "strict Alethe proof must measure non-zero alethe_certificate_bytes"
    );

    // 3. Zero-risk structural `no_trap`: `id_fn` has 0 trapping sites -> MUST record
    //    `ObligationStatus::ProvedKernel` (NEVER `ProvedAlethe` with empty proof_records!)
    //    AND emit an explicit `structural-ir-scan` `ProofRecord`!
    let rep_id = prove_source(
        "boss_no_trap_identity",
        src,
        Some("#spec id_fn { no_trap }"),
        &opts_cvc5_strict(),
    );
    let p_id = rep_id
        .proved
        .as_ref()
        .unwrap_or_else(|| panic!("diags={:?}", rep_id.diagnostics));
    assert_eq!(p_id.policy_verdict(), ProveVerdict::Proved);
    let nt_ob = p_id
        .trust_ledger
        .obligations
        .iter()
        .find(|o| o.name.contains("no_trap"))
        .expect("no_trap obligation present");
    assert_eq!(
        nt_ob.status,
        ObligationStatus::ProvedKernel,
        "zero-risk no_trap MUST be ProvedKernel (not ProvedAlethe with empty proof_records): {nt_ob:?}"
    );
    assert!(
        p_id.trust_ledger.kernel_checked_lemmas.iter().any(|r| {
            r.obligation == nt_ob.name
                && r.engine == "structural-ir-scan"
                && r.steps == 1
                && r.proof_object_checked
        }),
        "zero-risk no_trap MUST emit explicit structural-ir-scan ProofRecord: {:?}",
        p_id.trust_ledger.kernel_checked_lemmas
    );
}

// ============================================================================
// P1: Accurate Verdict Classification & Cache Version Bump
// ============================================================================

#[test]
fn p1_verdict_classification_never_conflates_rejection_or_solver_error_with_refuted() {
    // 1. Certificate rejection (`ProofCheckRejected`) -> `Incomplete` (NEVER `Refuted`!).
    let mut ledger_cert = TrustLedger::default();
    ledger_cert.record_obligation(
        "ob::cert".to_owned(),
        "L3-smt",
        ObligationStatus::Failed,
        "alethe proof rejected",
        None,
    );
    ledger_cert.failures.push(FailureRecord {
        obligation: "ob::cert".to_owned(),
        owner: Some("f".to_owned()),
        clause: Some("ob::cert".to_owned()),
        path_id: Some("p0".to_owned()),
        phase: "L3-smt".to_owned(),
        kind: FailureKind::ProofCheckRejected,
        reason: "--strict Alethe proof check failed".to_owned(),
        counterexample: None,
    });
    assert_eq!(
        ledger_cert.verdict_for_policy(ProofPolicy::StrictHybrid),
        ProveVerdict::Incomplete
    );
    assert_eq!(
        ledger_cert.verdict(VerificationLevel::Smt, true),
        ProveVerdict::Incomplete
    );

    // 2. SolverError / ToolUnavailable / TruncatedOrUnknown -> `Incomplete` (NEVER `Refuted`!).
    for kind in [
        FailureKind::SolverError,
        FailureKind::ToolUnavailable,
        FailureKind::TruncatedOrUnknown,
    ] {
        let mut l = TrustLedger::default();
        l.record_obligation("ob::err", "L3-smt", ObligationStatus::Failed, "err", None);
        l.failures.push(FailureRecord {
            obligation: "ob::err".to_owned(),
            owner: Some("f".to_owned()),
            clause: Some("ob::err".to_owned()),
            path_id: None,
            phase: "L3-smt".to_owned(),
            kind,
            reason: "infra failure".to_owned(),
            counterexample: None,
        });
        assert_eq!(
            l.verdict_for_policy(ProofPolicy::StrictHybrid),
            ProveVerdict::Incomplete,
            "{kind:?} MUST yield Incomplete under StrictHybrid"
        );
    }

    // 3. `CandidateCounterexample` -> `CandidateCounterexample` (NEVER `Refuted`!).
    let mut l_cand = TrustLedger::default();
    l_cand.record_obligation("ob::cand", "L3-smt", ObligationStatus::Failed, "cand", None);
    l_cand.failures.push(FailureRecord {
        obligation: "ob::cand".to_owned(),
        owner: Some("f".to_owned()),
        clause: Some("ob::cand".to_owned()),
        path_id: None,
        phase: "L3-smt".to_owned(),
        kind: FailureKind::CandidateCounterexample,
        reason: "over-approximated".to_owned(),
        counterexample: Some("sat".to_owned()),
    });
    assert_eq!(
        l_cand.verdict_for_policy(ProofPolicy::StrictHybrid),
        ProveVerdict::CandidateCounterexample
    );

    // 4. Cache encoder & semantic versions bumped to invalidate stale Rem & Convert proofs!
    const {
        assert!(PROOF_ENCODER_VERSION >= 3);
        assert!(PROOF_SEMANTIC_VERSION >= 3);
    }
}

// ============================================================================
// Round-2 P0-1: Checked `f64 -> f32` narrowing, total conversions, & signed `UnOp::Neg`
// ============================================================================

#[test]
fn r2_p0_1_f64_to_f32_narrowing_and_signed_neg_traps_never_proved() {
    // 1. Boss exact P0-1 counterexample (inline `pub #spec probe { no_trap }`) MUST be Refuted!
    let boss_probe_src = r#"
pub fn probe() -> i32 {
    let y = f32(1.0e40f64);
    return 7;
}
pub #spec probe { no_trap }
pub fn main() -> i64 { return 0; }
"#;
    for (tag, opts) in [("z3", opts_z3()), ("cvc5_strict", opts_cvc5_strict())] {
        let rep = prove_source(&format!("boss_r2_probe_{tag}"), boss_probe_src, None, &opts);
        let p = rep
            .proved
            .as_ref()
            .unwrap_or_else(|| panic!("probe ({tag}) diags={:?}", rep.diagnostics));
        assert_eq!(
            p.policy_verdict(),
            ProveVerdict::Refuted,
            "Boss P0-1 `f32(1.0e40f64)` ({tag}) MUST be Refuted (NEVER Proved)! obs={:?} failures={:?}",
            p.trust_ledger.obligations,
            p.trust_ledger.failures
        );
    }

    // 2. Exact `f64 -> f32` boundary tests, symbolic narrowing, widening, int->float, & signed Neg.
    let src = r#"
pub fn narrow_thresh_trap() -> f32 {
    return f32(3.4028235677973366e38f64);
}

pub fn narrow_neg_overflow() -> f32 {
    return f32(-1.0e40f64);
}

pub fn narrow_ok_small() -> f32 {
    return f32(1.5f64);
}

pub fn narrow_ok_f32_max() -> f32 {
    return f32(3.4028234663852886e38f64);
}

pub fn narrow_sym(x: f64) -> f32 {
    return f32(x);
}

pub fn narrow_guarded(x: f64) -> f32 {
    return f32(x);
}

pub fn narrow_guarded_body(x: f64) -> f32 {
    if -100.0f64 <= x && x <= 100.0f64 {
        return f32(x);
    }
    return 0.0f32;
}

pub fn widen_f32_to_f64(x: f32) -> f64 {
    return f64(x);
}

pub fn int_to_f64(x: i32) -> f64 {
    return f64(x);
}

pub fn neg_i32(x: i32) -> i32 {
    return -x;
}

pub fn main() -> i64 { return 0; }
"#;

    // 2a. Overflowing concrete & unguarded symbolic `f64 -> f32`, plus unguarded signed `-x`, MUST Refute!
    for (name, spec) in [
        ("narrow_thresh_trap", "#spec narrow_thresh_trap { no_trap }"),
        (
            "narrow_neg_overflow",
            "#spec narrow_neg_overflow { no_trap }",
        ),
        ("neg_i32", "#spec neg_i32 { no_trap }"),
    ] {
        for (tag, opts) in [("z3", opts_z3()), ("cvc5_strict", opts_cvc5_strict())] {
            let rep = prove_source(&format!("boss_r2_{name}_{tag}"), src, Some(spec), &opts);
            let p = rep
                .proved
                .as_ref()
                .unwrap_or_else(|| panic!("{name}/{tag} diags={:?}", rep.diagnostics));
            assert_eq!(
                p.policy_verdict(),
                ProveVerdict::Refuted,
                "{name} ({tag}) MUST be Refuted (NEVER Proved)! obs={:?} failures={:?}",
                p.trust_ledger.obligations,
                p.trust_ledger.failures
            );
        }
    }

    // 2b. Unguarded symbolic `narrow_sym(x: f64)` MUST NEVER prove (Refuted or Incomplete)!
    for (tag, opts) in [("z3", opts_z3()), ("cvc5_strict", opts_cvc5_strict())] {
        let rep = prove_source(
            &format!("boss_r2_narrow_sym_{tag}"),
            src,
            Some("#spec narrow_sym { no_trap }"),
            &opts,
        );
        let p = rep
            .proved
            .as_ref()
            .unwrap_or_else(|| panic!("narrow_sym/{tag} diags={:?}", rep.diagnostics));
        assert!(
            matches!(
                p.policy_verdict(),
                ProveVerdict::Refuted | ProveVerdict::Incomplete
            ),
            "symbolic `narrow_sym` ({tag}) MUST be Refuted or Incomplete (NEVER Proved)! got={:?} failures={:?}",
            p.policy_verdict(),
            p.trust_ledger.failures
        );
    }

    // 2c. Guarded symbolic `narrow_guarded(x: f64)` (both spec-guarded and body-guarded) MUST NEVER false-refute!
    for (name, spec) in [
        (
            "narrow_guarded",
            "#spec narrow_guarded { requires (-100) :> f64 <= x && x <= 100 :> f64\n no_trap }",
        ),
        (
            "narrow_guarded_body",
            "#spec narrow_guarded_body { no_trap }",
        ),
    ] {
        for (tag, opts) in [("z3", opts_z3()), ("cvc5_strict", opts_cvc5_strict())] {
            let rep = prove_source(&format!("boss_r2_{name}_{tag}"), src, Some(spec), &opts);
            let p = rep
                .proved
                .as_ref()
                .unwrap_or_else(|| panic!("{name}/{tag} diags={:?}", rep.diagnostics));
            assert_ne!(
                p.policy_verdict(),
                ProveVerdict::Refuted,
                "guarded `{name}` ({tag}) MUST NEVER false-refute! failures={:?}",
                p.trust_ledger.failures
            );
            if tag == "z3" {
                assert_eq!(
                    p.policy_verdict(),
                    ProveVerdict::Proved,
                    "guarded `{name}` must prove on Z3! failures={:?}",
                    p.trust_ledger.failures
                );
            }
        }
    }

    // 2d. Concrete safe `f64 -> f32` (`1.5`, `f32::MAX`) + total widening (`f32 -> f64`, `i32 -> f64`) MUST Prove!
    for (name, spec, expect_structural_kernel) in [
        (
            "narrow_ok_small",
            "#spec narrow_ok_small { no_trap }",
            false,
        ),
        (
            "narrow_ok_f32_max",
            "#spec narrow_ok_f32_max { no_trap }",
            false,
        ),
        (
            "widen_f32_to_f64",
            "#spec widen_f32_to_f64 { no_trap }",
            true,
        ),
        ("int_to_f64", "#spec int_to_f64 { no_trap }", true),
    ] {
        for (tag, opts) in [("z3", opts_z3()), ("cvc5_strict", opts_cvc5_strict())] {
            let rep = prove_source(&format!("boss_r2_{name}_{tag}"), src, Some(spec), &opts);
            let p = rep
                .proved
                .as_ref()
                .unwrap_or_else(|| panic!("{name}/{tag} diags={:?}", rep.diagnostics));
            assert_eq!(
                p.policy_verdict(),
                ProveVerdict::Proved,
                "{name} ({tag}) MUST Prove! failures={:?}",
                p.trust_ledger.failures
            );
            let prof = p
                .profiles
                .iter()
                .find(|pr| pr.name.ends_with(name))
                .unwrap_or_else(|| panic!("profile missing for {name}"));
            assert_eq!(
                prof.no_arith_trap, expect_structural_kernel,
                "classify_function no_arith_trap mismatch for {name}: {prof:?}"
            );
            if expect_structural_kernel {
                let nt = p
                    .trust_ledger
                    .obligations
                    .iter()
                    .find(|o| o.name.contains("no_trap"))
                    .expect("no_trap obligation");
                assert_eq!(
                    nt.status,
                    ObligationStatus::ProvedKernel,
                    "total conversion {name} should prove via structural-ir-scan ProvedKernel: {nt:?}"
                );
            }
            // Verify classifier also marks `neg_i32` and `narrow_sym` as having trap sites!
            let neg_prof = p
                .profiles
                .iter()
                .find(|pr| pr.name.ends_with("neg_i32"))
                .expect("neg_i32 profile");
            assert!(
                !neg_prof.no_arith_trap && !neg_prof.arith_trap_sites.is_empty(),
                "signed UnOp::Neg MUST be recorded in arith_trap_sites: {neg_prof:?}"
            );
            let sym_prof = p
                .profiles
                .iter()
                .find(|pr| pr.name.ends_with("narrow_sym"))
                .expect("narrow_sym profile");
            assert!(
                !sym_prof.no_arith_trap && !sym_prof.arith_trap_sites.is_empty(),
                "f64 -> f32 Convert MUST be recorded in arith_trap_sites: {sym_prof:?}"
            );
        }
    }
}

// ============================================================================
// Round-2 P1: Function `#spec` Existential Constructive Witness (Item 03)
// ============================================================================

#[test]
fn r2_p1_spec_ensures_existential_constructive_witness_soundness() {
    // 1. Boss exact Item 03 positive case: MUST Prove under `StrictHybrid` with ZERO cvc5 crash!
    let pos_src = r#"
pub fn f() -> i32 { return 0; }
pub #spec f { ensures exists i: u8, i == 255 }
pub fn main() -> i64 { return 0; }
"#;
    for (tag, opts) in [("z3", opts_z3()), ("cvc5_strict", opts_cvc5_strict())] {
        let rep = prove_source(&format!("boss_r2_exists_255_{tag}"), pos_src, None, &opts);
        let p = rep
            .proved
            .as_ref()
            .unwrap_or_else(|| panic!("exists_255/{tag} diags={:?}", rep.diagnostics));
        assert_eq!(
            p.policy_verdict(),
            ProveVerdict::Proved,
            "Item 03 `ensures exists i: u8, i == 255` ({tag}) MUST Prove cleanly! obs={:?} failures={:?}",
            p.trust_ledger.obligations,
            p.trust_ledger.failures
        );
        assert!(
            p.trust_ledger
                .kernel_checked_lemmas
                .iter()
                .any(|r| r.engine == "zil-kernel-exists-witness" && r.proof_object_checked),
            "must record zil-kernel-exists-witness ProofRecord: {:?}",
            p.trust_ledger.kernel_checked_lemmas
        );
    }

    // 2. Concrete `result` witness positive control: `ensures exists i: u8, i == result`.
    let res_src = r#"
pub fn g() -> i32 { return 42; }
pub #spec g { ensures exists i: u8, i == result }
pub fn main() -> i64 { return 0; }
"#;
    let rep_res = prove_source("boss_r2_exists_result", res_src, None, &opts_cvc5_strict());
    let p_res = rep_res
        .proved
        .as_ref()
        .unwrap_or_else(|| panic!("exists_result diags={:?}", rep_res.diagnostics));
    assert_eq!(
        p_res.policy_verdict(),
        ProveVerdict::Proved,
        "`ensures exists i: u8, i == result` for `return 42` MUST Prove under StrictHybrid! failures={:?}",
        p_res.trust_ledger.failures
    );

    // 3. Out-of-range witness (`i == 256` for `u8`): MUST be REJECTED (Refuted, NEVER Proved)!
    let oob_src = r#"
pub fn f() -> i32 { return 0; }
pub #spec f { ensures exists i: u8, i == 256 }
pub fn main() -> i64 { return 0; }
"#;
    for (tag, opts) in [("z3", opts_z3()), ("cvc5_strict", opts_cvc5_strict())] {
        let rep = prove_source(&format!("boss_r2_exists_256_{tag}"), oob_src, None, &opts);
        let p = rep
            .proved
            .as_ref()
            .unwrap_or_else(|| panic!("exists_256/{tag} diags={:?}", rep.diagnostics));
        assert_eq!(
            p.policy_verdict(),
            ProveVerdict::Refuted,
            "`ensures exists i: u8, i == 256` ({tag}) MUST be Refuted (NEVER Proved)! failures={:?}",
            p.trust_ledger.failures
        );
    }

    // 4. Undefinedness hidden in existential body (`i == 1 || (8 / i == 1)` fails D at `i = 0`):
    //    MUST be REJECTED (Refuted, NEVER Proved)!
    let div0_src = r#"
pub fn f() -> i32 { return 0; }
pub #spec f { ensures exists i: u8, i == 1 || (8 / i == 1) }
pub fn main() -> i64 { return 0; }
"#;
    for (tag, opts) in [("z3", opts_z3()), ("cvc5_strict", opts_cvc5_strict())] {
        let rep = prove_source(&format!("boss_r2_exists_div0_{tag}"), div0_src, None, &opts);
        let p = rep
            .proved
            .as_ref()
            .unwrap_or_else(|| panic!("exists_div0/{tag} diags={:?}", rep.diagnostics));
        assert_eq!(
            p.policy_verdict(),
            ProveVerdict::Refuted,
            "`ensures exists i: u8, i == 1 || (8 / i == 1)` ({tag}) MUST be Refuted (div0 at i=0, NEVER Proved)! failures={:?}",
            p.trust_ledger.failures
        );
    }
}

// ============================================================================
// Round-3 P0-1: Spec Calls to Program Functions & Methods Soundness
// ============================================================================

#[test]
fn r3_p0_1_spec_calls_to_program_fns_and_methods_soundness() {
    // Cache version bump invalidates all pre-Round-3 cached proofs.
    const {
        assert!(PROOF_ENCODER_VERSION >= 4);
        assert!(PROOF_SEMANTIC_VERSION >= 4);
    }

    // 1. Exact Boss negative counterexamples: ALL MUST be Refuted (NEVER Proved)!
    let refuted_cases: &[(&str, &str)] = &[
        (
            "edgefloat_changed",
            r#"
pub fn helper() -> i32 {
    let y = f32(1.0e40f64);
    return 7i32;
}
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures result == helper() }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "edgefloat_negative",
            r#"
pub fn helper() -> i32 {
    let y = f32(-1.0e40f64);
    return 7i32;
}
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures result == helper() }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "edgeadd_changed",
            r#"
pub fn helper() -> i32 {
    let y: i32 = 2147483647i32 + 1i32;
    return y - 2147483641i32;
}
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures result == helper() }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "edgediv_changed",
            r#"
pub fn helper(x: i32) -> i32 {
    return 1i32 / x;
}
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures helper(0) == helper(0) }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "fn_body_oob",
            r#"
pub fn foo(x: u8) -> u8 { return x; }
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures foo(256) == 256 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "fn_body_undef",
            r#"
pub fn foo(x: u8) -> u8 { return x; }
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures foo(1 / 0) == foo(1 / 0) }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "edgeadd_wrong",
            r#"
pub fn helper() -> i32 {
    let y: i32 = 100i32 + 1i32;
    return y - 93i32;
}
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures result == helper() }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "method_trap_float",
            r#"
pub struct Boxed { pub v: i32 }
impl Boxed {
    pub fn trap_val(self^) -> i32 {
        let y = f32(1.0e40f64);
        return self.v;
    }
}
pub fn f(b: Boxed^) -> i32 { return b.v; }
pub #spec f { ensures result == b.trap_val() }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "method_trap_div0",
            r#"
pub struct Boxed { pub v: i32 }
impl Boxed {
    pub fn div_val(self^, d: i32) -> i32 {
        return self.v / d;
    }
}
pub fn f(b: Boxed^) -> i32 { return b.v; }
pub #spec f { ensures b.div_val(0) == b.div_val(0) }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "method_oob_arg",
            r#"
pub struct Boxed { pub v: i32 }
impl Boxed {
    pub fn take_u8(self^, x: u8) -> u8 { return x; }
}
pub fn f(b: Boxed^) -> i32 { return b.v; }
pub #spec f { ensures b.take_u8(256) == 256 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "method_undef_arg",
            r#"
pub struct Boxed { pub v: i32 }
impl Boxed {
    pub fn take_u8(self^, x: u8) -> u8 { return x; }
}
pub fn f(b: Boxed^) -> i32 { return b.v; }
pub #spec f { ensures b.take_u8(1 / 0) == b.take_u8(1 / 0) }
pub fn main() -> i64 { return 0; }
"#,
        ),
    ];

    for (name, src) in refuted_cases {
        for (tag, opts) in [("z3", opts_z3()), ("cvc5_strict", opts_cvc5_strict())] {
            let rep = prove_source(&format!("boss_r3_{name}_{tag}"), src, None, &opts);
            let p = rep
                .proved
                .as_ref()
                .unwrap_or_else(|| panic!("{name}/{tag} diags={:?}", rep.diagnostics));
            assert_eq!(
                p.policy_verdict(),
                ProveVerdict::Refuted,
                "{name} ({tag}) MUST be Refuted (NEVER Proved)! obs={:?} failures={:?}",
                p.trust_ledger.obligations,
                p.trust_ledger.failures
            );
        }
    }

    // 2. Arg type mismatches (`fn-typed` and method equivalent): MUST be SpecError!
    let type_error_cases: &[(&str, &str)] = &[
        (
            "fn_typed",
            r#"
pub fn foo(x: u8) -> u8 { return x; }
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures foo(true) == foo(true) }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "method_typed",
            r#"
pub struct Boxed { pub v: i32 }
impl Boxed {
    pub fn take_u8(self^, x: u8) -> u8 { return x; }
}
pub fn f(b: Boxed^) -> i32 { return b.v; }
pub #spec f { ensures b.take_u8(true) == b.take_u8(true) }
pub fn main() -> i64 { return 0; }
"#,
        ),
    ];

    for (name, src) in type_error_cases {
        for (tag, opts) in [("z3", opts_z3()), ("cvc5_strict", opts_cvc5_strict())] {
            let rep = prove_source(&format!("boss_r3_{name}_{tag}"), src, None, &opts);
            let p = rep
                .proved
                .as_ref()
                .unwrap_or_else(|| panic!("{name}/{tag} diags={:?}", rep.diagnostics));
            assert_eq!(
                p.policy_verdict(),
                ProveVerdict::SpecError,
                "{name} ({tag}) MUST be SpecError! obs={:?} failures={:?}",
                p.trust_ledger.obligations,
                p.trust_ledger.failures
            );
        }
    }

    // 3. Positive controls & short-circuit unevaluated branches: MUST all Prove!
    let proved_cases: &[(&str, &str)] = &[
        (
            "edgefloat_original",
            r#"
pub fn helper() -> i32 {
    let y = f32(1.0f64);
    return 7i32;
}
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures result == helper() }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "edgeadd_safe",
            r#"
pub fn helper() -> i32 {
    let y: i32 = 100i32 + 1i32;
    return y - 94i32;
}
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures result == helper() }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "short_circuit_implies_trapping_helper",
            r#"
pub fn helper() -> i32 {
    let y = f32(1.0e40f64);
    return 7i32;
}
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures false ==> helper() == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "short_circuit_and_trapping_helper",
            r#"
pub fn helper(x: i32) -> i32 {
    return 1i32 / x;
}
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures !(false && helper(0) == 7) }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "method_safe_val",
            r#"
pub struct Boxed { pub v: i32 }
impl Boxed {
    pub fn safe_val(self^) -> i32 { return self.v; }
}
pub fn f(b: Boxed^) -> i32 { return b.v; }
pub #spec f { ensures result == b.safe_val() }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "method_safe_u8_arg",
            r#"
pub struct Boxed { pub v: i32 }
impl Boxed {
    pub fn take_u8(self^, x: u8) -> u8 { return x; }
}
pub fn f(b: Boxed^) -> i32 { return b.v; }
pub #spec f { ensures b.take_u8(255) == 255 }
pub fn main() -> i64 { return 0; }
"#,
        ),
    ];

    for (name, src) in proved_cases {
        for (tag, opts) in [("z3", opts_z3()), ("cvc5_strict", opts_cvc5_strict())] {
            let rep = prove_source(&format!("boss_r3_{name}_{tag}"), src, None, &opts);
            let p = rep
                .proved
                .as_ref()
                .unwrap_or_else(|| panic!("{name}/{tag} diags={:?}", rep.diagnostics));
            assert_eq!(
                p.policy_verdict(),
                ProveVerdict::Proved,
                "{name} ({tag}) MUST Prove! obs={:?} failures={:?}",
                p.trust_ledger.obligations,
                p.trust_ledger.failures
            );
        }
    }
}

// ============================================================================
// Round-3 P1: `#model fn` Resolution in Function `#spec`
// ============================================================================

#[test]
fn r3_p1_spec_calls_to_model_fns_soundness() {
    // 1. Positive cases: public `#model`, private `#model`, and symbolic `u8` parameter -> Proved!
    let proved_cases: &[(&str, &str)] = &[
        (
            "pub_model_255",
            r#"
pub #model fn foo(x: u8) -> u8 { x }
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures foo(255) == 255 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "priv_model_255",
            r#"
#model fn foo(x: u8) -> u8 { x }
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures foo(255) == 255 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "model_symbolic_u8",
            r#"
pub #model fn foo(x: u8) -> u8 { x }
pub fn g(x: u8) -> u8 { return x; }
pub #spec g { ensures result == foo(x) }
pub fn main() -> i64 { return 0; }
"#,
        ),
    ];

    for (name, src) in proved_cases {
        for (tag, opts) in [("z3", opts_z3()), ("cvc5_strict", opts_cvc5_strict())] {
            let rep = prove_source(&format!("boss_r3_p1_{name}_{tag}"), src, None, &opts);
            let p = rep
                .proved
                .as_ref()
                .unwrap_or_else(|| panic!("{name}/{tag} diags={:?}", rep.diagnostics));
            assert_eq!(
                p.policy_verdict(),
                ProveVerdict::Proved,
                "{name} ({tag}) MUST Prove! obs={:?} failures={:?}",
                p.trust_ledger.obligations,
                p.trust_ledger.failures
            );
        }
    }

    // 2. Out-of-range / undefined argument to `#model fn` -> Refuted (NEVER Proved)!
    let refuted_cases: &[(&str, &str)] = &[
        (
            "pub_model_256",
            r#"
pub #model fn foo(x: u8) -> u8 { x }
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures foo(256) == 256 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "priv_model_256",
            r#"
#model fn foo(x: u8) -> u8 { x }
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures foo(256) == 256 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "model_div0_arg",
            r#"
pub #model fn foo(x: u8) -> u8 { x }
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures foo(1 / 0) == foo(1 / 0) }
pub fn main() -> i64 { return 0; }
"#,
        ),
    ];

    for (name, src) in refuted_cases {
        for (tag, opts) in [("z3", opts_z3()), ("cvc5_strict", opts_cvc5_strict())] {
            let rep = prove_source(&format!("boss_r3_p1_{name}_{tag}"), src, None, &opts);
            let p = rep
                .proved
                .as_ref()
                .unwrap_or_else(|| panic!("{name}/{tag} diags={:?}", rep.diagnostics));
            assert_eq!(
                p.policy_verdict(),
                ProveVerdict::Refuted,
                "{name} ({tag}) MUST be Refuted (NEVER Proved)! obs={:?} failures={:?}",
                p.trust_ledger.obligations,
                p.trust_ledger.failures
            );
        }
    }

    // 3. Invalid `#model` bodies and ill-typed `#model` calls -> SpecError (NEVER Proved)!
    let spec_error_cases: &[(&str, &str)] = &[
        (
            "illegal_model_ret_oob",
            r#"
pub #model fn bad(x: u8) -> u8 { 256 }
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures bad(1) == 256 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "illegal_model_div0",
            r#"
pub #model fn bad(x: u8) -> u8 { x / 0 }
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures bad(1) == bad(1) }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "model_arg_type_mismatch",
            r#"
pub #model fn foo(x: u8) -> u8 { x }
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures foo(true) == foo(true) }
pub fn main() -> i64 { return 0; }
"#,
        ),
    ];

    for (name, src) in spec_error_cases {
        for (tag, opts) in [("z3", opts_z3()), ("cvc5_strict", opts_cvc5_strict())] {
            let rep = prove_source(&format!("boss_r3_p1_{name}_{tag}"), src, None, &opts);
            let p = rep
                .proved
                .as_ref()
                .unwrap_or_else(|| panic!("{name}/{tag} diags={:?}", rep.diagnostics));
            assert_eq!(
                p.policy_verdict(),
                ProveVerdict::SpecError,
                "{name} ({tag}) MUST be SpecError! obs={:?} failures={:?}",
                p.trust_ledger.obligations,
                p.trust_ledger.failures
            );
        }
    }
}

// ============================================================================
// Round-4 P0-2: Unified Recursive Type Checking for ALL Spec & Lemma Calls
// ============================================================================

#[test]
fn r4_p0_2_unified_recursive_type_checking_arrays_slices_tuples_structs_generics_models() {
    // 1. ALL ill-typed calls across arrays, nested arrays, literals, slices, Vec, tuples,
    //    structs, generics, error unions, floats, machine-int widths, methods, models, and
    //    lemmas MUST fail with `SpecError` (NEVER `Proved`, even on constant-returning callees,
    //    unused parameters, reflexive `f(a) == f(a)`, short-circuit `false && ...`, or nested calls)!
    let spec_error_cases: &[(&str, &str)] = &[
        // --- Fixed-size array length mismatches (Boss exact counterexample!) ---
        (
            "arr_len_mismatch_const_callee",
            r#"
pub fn k(a: [i32; 3]) -> i32 { return 7i32; }
pub fn f(a: [i32; 2]) -> i32 { return 7i32; }
pub #spec f { ensures k(a) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "arr_len_mismatch_unused_param",
            r#"
pub fn ignore(x: [i32; 3]) -> i32 { return 0i32; }
pub fn f(a: [i32; 2]) -> i32 { return 0i32; }
pub #spec f { ensures ignore(a) == 0 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "arr_len_mismatch_reflexive",
            r#"
pub fn k(a: [i32; 3]) -> i32 { return 7i32; }
pub fn f(a: [i32; 2]) -> i32 { return 7i32; }
pub #spec f { ensures k(a) == k(a) }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "arr_len_mismatch_short_circuit_and",
            r#"
pub fn k(a: [i32; 3]) -> i32 { return 7i32; }
pub fn f(a: [i32; 2]) -> i32 { return 7i32; }
pub #spec f { ensures !(false && k(a) == 7) }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "arr_len_mismatch_short_circuit_or",
            r#"
pub fn k(a: [i32; 3]) -> i32 { return 7i32; }
pub fn f(a: [i32; 2]) -> i32 { return 7i32; }
pub #spec f { ensures true || k(a) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "arr_len_mismatch_nested_call",
            r#"
pub fn inner(a: [i32; 3]) -> i32 { return 7i32; }
pub fn outer(x: i32) -> i32 { return x; }
pub fn f(a: [i32; 2]) -> i32 { return 7i32; }
pub #spec f { ensures outer(inner(a)) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        // --- Fixed-size array element type mismatches (Boss exact counterexample!) ---
        (
            "arr_elem_i32_vs_bool",
            r#"
pub fn k(a: [bool; 2]) -> i32 { return 7i32; }
pub fn f(a: [i32; 2]) -> i32 { return 7i32; }
pub #spec f { ensures k(a) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "arr_elem_i32_vs_u8",
            r#"
pub fn k(a: [u8; 2]) -> i32 { return 7i32; }
pub fn f(a: [i32; 2]) -> i32 { return 7i32; }
pub #spec f { ensures k(a) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "arr_elem_i32_vs_i64",
            r#"
pub fn k(a: [i64; 2]) -> i32 { return 7i32; }
pub fn f(a: [i32; 2]) -> i32 { return 7i32; }
pub #spec f { ensures k(a) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        // --- Nested array mismatches ---
        (
            "nested_arr_dim_swap",
            r#"
pub fn k(a: [[i32; 3]; 2]) -> i32 { return 7i32; }
pub fn f(a: [[i32; 2]; 3]) -> i32 { return 7i32; }
pub #spec f { ensures k(a) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "nested_arr_elem_mismatch",
            r#"
pub fn k(a: [[bool; 2]; 3]) -> i32 { return 7i32; }
pub fn f(a: [[i32; 2]; 3]) -> i32 { return 7i32; }
pub #spec f { ensures k(a) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        // --- Array / list literals ---
        (
            "list_lit_len_mismatch",
            r#"
pub fn k(a: [i32; 3]) -> i32 { return 7i32; }
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures k([1, 2]) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "list_lit_elem_mismatch",
            r#"
pub fn k(a: [bool; 2]) -> i32 { return 7i32; }
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures k([1, 2]) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "list_lit_heterogeneous",
            r#"
pub fn k(a: [i32; 2]) -> i32 { return 7i32; }
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures k([1, true]) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        // --- Dynamic slice / Vec vs fixed array ---
        (
            "slice_passed_to_fixed_arr",
            r#"
pub fn k(a: [i32; 2]) -> i32 { return 7i32; }
pub fn f(s: [i32]^) -> i32 { return 7i32; }
pub #spec f { ensures k(s) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "vec_passed_to_fixed_arr",
            r#"
pub fn k(a: [i32; 2]) -> i32 { return 7i32; }
pub fn f(v: Vec<i32>^) -> i32 { return 7i32; }
pub #spec f { ensures k(v) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "bool_arr_passed_to_i32_slice",
            r#"
pub fn k(s: [i32]^) -> i32 { return 7i32; }
pub fn f(a: [bool; 2]) -> i32 { return 7i32; }
pub #spec f { ensures k(a) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        // --- Struct nominal identity mismatch ---
        (
            "struct_nominal_mismatch",
            r#"
pub struct A { pub x: i32 }
pub struct B { pub x: i32 }
pub fn k(a: A) -> i32 { return 7i32; }
pub fn f(b: B) -> i32 { return 7i32; }
pub #spec f { ensures k(b) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        // --- Generic instantiation mismatches ---
        (
            "generic_pair_instantiation_mismatch",
            r#"
pub struct Pair<T, U> { pub a: T, pub b: U }
pub fn k(p: Pair<i32, i32>) -> i32 { return 7i32; }
pub fn f(p: Pair<i32, bool>) -> i32 { return 7i32; }
pub #spec f { ensures k(p) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "generic_box_instantiation_mismatch",
            r#"
pub struct Box<T> { pub val: T }
pub fn k(b: Box<bool>) -> i32 { return 7i32; }
pub fn f(b: Box<i32>) -> i32 { return 7i32; }
pub #spec f { ensures k(b) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        // --- Tuple mismatches ---
        (
            "tuple_elem_mismatch",
            r#"
pub fn k(t: (i32, i32)) -> i32 { return 7i32; }
pub fn f(t: (i32, bool)) -> i32 { return 7i32; }
pub #spec f { ensures k(t) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "tuple_arity_mismatch",
            r#"
pub fn k(t: (i32, bool, i32)) -> i32 { return 7i32; }
pub fn f(t: (i32, bool)) -> i32 { return 7i32; }
pub #spec f { ensures k(t) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        // --- ErrorUnion mismatches ---
        (
            "error_union_ok_mismatch",
            r#"
pub struct ErrA { pub code: i32 }
pub fn k(r: bool!ErrA) -> i32 { return 7i32; }
pub fn f(r: i32!ErrA) -> i32 { return 7i32; }
pub #spec f { ensures k(r) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "error_union_err_mismatch",
            r#"
pub struct ErrA { pub code: i32 }
pub struct ErrB { pub code: i32 }
pub fn k(r: i32!ErrB) -> i32 { return 7i32; }
pub fn f(r: i32!ErrA) -> i32 { return 7i32; }
pub #spec f { ensures k(r) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        // --- Scalar float & machine integer width mismatches ---
        (
            "float_f32_to_f64_mismatch",
            r#"
pub fn k(x: f64) -> i32 { return 7i32; }
pub fn f(x: f32) -> i32 { return 7i32; }
pub #spec f { ensures k(x) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "scalar_i32_to_u8_mismatch",
            r#"
pub fn k(y: u8) -> i32 { return 7i32; }
pub fn f(x: i32) -> i32 { return 7i32; }
pub #spec f { ensures k(x) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        // --- Method call & #model fn call mismatches in #spec ---
        (
            "method_call_arr_len_mismatch",
            r#"
pub struct S { pub v: i32 }
impl S {
    pub fn m(self^, a: [i32; 3]) -> i32 { return 7i32; }
}
pub fn f(s: S^, a: [i32; 2]) -> i32 { return 7i32; }
pub #spec f { ensures s.m(a) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "method_call_struct_mismatch",
            r#"
pub struct A { pub x: i32 }
pub struct B { pub x: i32 }
pub struct S { pub v: i32 }
impl S {
    pub fn m(self^, a: A) -> i32 { return 7i32; }
}
pub fn f(s: S^, b: B) -> i32 { return 7i32; }
pub #spec f { ensures s.m(b) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "spec_model_call_arr_len_mismatch",
            r#"
pub #model fn m_arr(a: [i32; 3]) -> i32 { 7 }
pub fn f(a: [i32; 2]) -> i32 { return 7i32; }
pub #spec f { ensures m_arr(a) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "spec_model_call_struct_mismatch",
            r#"
pub struct A { pub x: i32 }
pub struct B { pub x: i32 }
pub fn use_a(a: A) -> i32 { return a.x; }
pub #model fn m_a(a: A) -> i32 { 7 }
pub fn f(b: B) -> i32 { return 7i32; }
pub #spec f { ensures m_a(b) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        // --- #lemma calls (smt and refl) with mismatched array / struct / generic / tuple types ---
        (
            "lemma_smt_model_arr_len_mismatch",
            r#"
pub #model fn m_arr(a: [i32; 3]) -> i32 { 7 }
#lemma bad_len(a: [i32; 2]) {
    ensures m_arr(a) == 7
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "lemma_refl_model_arr_elem_mismatch",
            r#"
pub #model fn m_arr(a: [bool; 2]) -> i32 { 7 }
#lemma bad_elem(a: [i32; 2]) {
    ensures m_arr(a) == m_arr(a)
    #proof { refl }
}
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "lemma_smt_model_struct_mismatch",
            r#"
pub struct A { pub x: i32 }
pub struct B { pub x: i32 }
pub fn use_ab(a: A, b: B) -> i32 { return a.x + b.x; }
pub #model fn m_a(a: A) -> i32 { 7 }
#lemma bad_struct(b: B) {
    ensures m_a(b) == 7
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "lemma_smt_model_generic_mismatch",
            r#"
pub struct Pair<T, U> { pub a: T, pub b: U }
pub fn use_pair(p: Pair<i32, i32>) -> i32 { return 7i32; }
pub #model fn m_pair(p: Pair<i32, i32>) -> i32 { 7 }
#lemma bad_pair(p: Pair<i32, bool>) {
    ensures m_pair(p) == 7
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "lemma_smt_model_tuple_mismatch",
            r#"
pub #model fn m_tup(t: (i32, i32)) -> i32 { 7 }
#lemma bad_tup(t: (i32, bool)) {
    ensures m_tup(t) == 7
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "lemma_smt_slice_to_fixed_arr_mismatch",
            r#"
pub #model fn m_arr(a: [i32; 2]) -> i32 { 7 }
#lemma bad_seq(xs: Seq<i32>) {
    ensures m_arr(xs) == 7
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#,
        ),
    ];

    for (name, src) in spec_error_cases {
        for (tag, opts) in [("z3", opts_z3()), ("cvc5_strict", opts_cvc5_strict())] {
            let rep = prove_source(&format!("boss_r4_p0_2_{name}_{tag}"), src, None, &opts);
            let p = rep
                .proved
                .as_ref()
                .unwrap_or_else(|| panic!("{name}/{tag} diags={:?}", rep.diagnostics));
            assert_eq!(
                p.policy_verdict(),
                ProveVerdict::SpecError,
                "{name} ({tag}) MUST be SpecError (NEVER Proved)! obs={:?} failures={:?}",
                p.trust_ledger.obligations,
                p.trust_ledger.failures
            );
            assert!(
                p.trust_ledger
                    .failures
                    .iter()
                    .all(|f| !f.reason.contains("unknown formal type")),
                "{name} ({tag}) failed with unknown formal type instead of a genuine type mismatch: {:?}",
                p.trust_ledger.failures
            );
        }
    }

    // 2. Out-of-range array literal element (`[256, 0]` -> `[u8; 2]`): MUST be rejected (NEVER Proved)!
    let oob_arr_lit_spec = r#"
pub fn k(a: [u8; 2]) -> i32 { return 7i32; }
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures k([256, 0]) == 7 }
pub fn main() -> i64 { return 0; }
"#;
    for (tag, opts) in [("z3", opts_z3()), ("cvc5_strict", opts_cvc5_strict())] {
        let rep = prove_source(
            &format!("boss_r4_p0_2_oob_arr_lit_{tag}"),
            oob_arr_lit_spec,
            None,
            &opts,
        );
        let p = rep
            .proved
            .as_ref()
            .unwrap_or_else(|| panic!("oob_arr_lit/{tag} diags={:?}", rep.diagnostics));
        assert_eq!(
            p.policy_verdict(),
            ProveVerdict::Refuted,
            "oob array literal [256, 0] -> [u8; 2] ({tag}) MUST be Refuted (NEVER Proved)! obs={:?} failures={:?}",
            p.trust_ledger.obligations,
            p.trust_ledger.failures
        );
    }

    let oob_arr_lit_lemma = r#"
pub #model fn k(a: [u8; 2]) -> i32 { 7 }
#lemma bad_lit() {
    ensures k([256, 0]) == 7
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#;
    for (tag, opts) in [("z3", opts_z3()), ("cvc5_strict", opts_cvc5_strict())] {
        let rep = prove_source(
            &format!("boss_r4_p0_2_oob_arr_lit_lemma_{tag}"),
            oob_arr_lit_lemma,
            None,
            &opts,
        );
        let p = rep
            .proved
            .as_ref()
            .unwrap_or_else(|| panic!("oob_arr_lit_lemma/{tag} diags={:?}", rep.diagnostics));
        assert_eq!(
            p.policy_verdict(),
            ProveVerdict::SpecError,
            "oob array literal in #lemma ({tag}) MUST be SpecError! obs={:?} failures={:?}",
            p.trust_ledger.obligations,
            p.trust_ledger.failures
        );
    }

    // 3. Multi-module nominal identity: `m1.Item` passed to `fn k(x: m2.Item)` MUST be `SpecError`!
    let tmp_dir =
        std::env::temp_dir().join(format!("zil_r4_p0_2_multimod_adt_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).expect("create temp dir");
    std::fs::write(tmp_dir.join("m1.zil"), "pub struct Item { pub x: i32 }\n").unwrap();
    std::fs::write(tmp_dir.join("m2.zil"), "pub struct Item { pub x: i32 }\n").unwrap();
    let entry_path = tmp_dir.join("main.zil");
    std::fs::write(
        &entry_path,
        r#"
import m1;
import m2;
pub fn k(x: m2.Item) -> i32 { return 7i32; }
pub fn f(x: m1.Item) -> i32 { return 7i32; }
pub #spec f { ensures k(x) == 7 }
pub fn main() -> i64 { return 0; }
"#,
    )
    .unwrap();
    for (tag, opts) in [("z3", opts_z3()), ("cvc5_strict", opts_cvc5_strict())] {
        let rep = prove_path(&entry_path, &opts);
        let p = rep
            .proved
            .as_ref()
            .unwrap_or_else(|| panic!("multimod_adt/{tag} diags={:?}", rep.diagnostics));
        assert_eq!(
            p.policy_verdict(),
            ProveVerdict::SpecError,
            "m1.Item passed to m2.Item ({tag}) MUST be SpecError! obs={:?} failures={:?}",
            p.trust_ledger.obligations,
            p.trust_ledger.failures
        );
    }
    let _ = std::fs::remove_dir_all(&tmp_dir);

    // 4. Positive controls: exact composite/generic/method/model matches MUST ALL `Proved`!
    let proved_cases: &[(&str, &str)] = &[
        (
            "arr_exact_match",
            r#"
pub fn k(a: [i32; 2]) -> i32 { return 7i32; }
pub fn f(a: [i32; 2]) -> i32 { return 7i32; }
pub #spec f { ensures k(a) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "nested_arr_exact_match",
            r#"
pub fn k(a: [[i32; 2]; 3]) -> i32 { return 7i32; }
pub fn f(a: [[i32; 2]; 3]) -> i32 { return 7i32; }
pub #spec f { ensures k(a) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "list_lit_exact_match",
            r#"
pub fn k(a: [i32; 2]) -> i32 { return 7i32; }
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures k([1, 2]) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "list_lit_u8_in_range",
            r#"
pub fn k(a: [u8; 2]) -> i32 { return 7i32; }
pub fn f() -> i32 { return 7i32; }
pub #spec f { ensures k([255, 0]) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "arr_to_matching_slice",
            r#"
pub fn k(s: [i32]^) -> i32 { return 7i32; }
pub fn f(a: [i32; 2]) -> i32 { return 7i32; }
pub #spec f { ensures k(a) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "struct_exact_match",
            r#"
pub struct A { pub x: i32 }
pub fn k(a: A) -> i32 { return 7i32; }
pub fn f(a: A) -> i32 { return 7i32; }
pub #spec f { ensures k(a) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "generic_pair_exact_match",
            r#"
pub struct Pair<T, U> { pub a: T, pub b: U }
pub fn k(p: Pair<i32, i32>) -> i32 { return 7i32; }
pub fn f(p: Pair<i32, i32>) -> i32 { return 7i32; }
pub #spec f { ensures k(p) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "tuple_exact_match",
            r#"
pub fn k(t: (i32, i32)) -> i32 { return 7i32; }
pub fn f(t: (i32, i32)) -> i32 { return 7i32; }
pub #spec f { ensures k(t) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "error_union_exact_match",
            r#"
pub struct ErrA { pub code: i32 }
pub fn k(r: i32!ErrA) -> i32 { return 7i32; }
pub fn f(r: i32!ErrA) -> i32 { return 7i32; }
pub #spec f { ensures k(r) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "method_exact_arr_match",
            r#"
pub struct S { pub v: i32 }
impl S {
    pub fn m(self^, a: [i32; 2]) -> i32 { return 7i32; }
}
pub fn f(s: S^, a: [i32; 2]) -> i32 { return 7i32; }
pub #spec f { ensures s.m(a) == 7 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "model_exact_arr_and_u8_to_math_int",
            r#"
pub #model fn m_arr(a: [i32; 2]) -> i32 { 7 }
pub #model fn m_int(n: Int) -> Int { n + 1 }
pub fn f(a: [i32; 2], x: u8) -> i32 { return 7i32; }
pub #spec f { ensures m_arr(a) == 7 && m_int(x) == x + 1 }
pub fn main() -> i64 { return 0; }
"#,
        ),
        (
            "lemma_exact_arr_and_pair",
            r#"
pub struct Pair<T, U> { pub a: T, pub b: U }
pub fn use_pair(p: Pair<i32, i32>) -> i32 { return 7i32; }
pub #model fn m_arr(a: [i32; 2]) -> i32 { 7 }
pub #model fn m_pair(p: Pair<i32, i32>) -> i32 { 7 }
#lemma ok_all(a: [i32; 2], p: Pair<i32, i32>) {
    ensures m_arr(a) == 7 && m_pair(p) == 7
    #proof { smt }
}
pub fn main() -> i64 { return 0; }
"#,
        ),
    ];

    for (name, src) in proved_cases {
        for (tag, opts) in [("z3", opts_z3()), ("cvc5_strict", opts_cvc5_strict())] {
            let rep = prove_source(&format!("boss_r4_p0_2_ok_{name}_{tag}"), src, None, &opts);
            let p = rep
                .proved
                .as_ref()
                .unwrap_or_else(|| panic!("ok_{name}/{tag} diags={:?}", rep.diagnostics));
            assert_eq!(
                p.policy_verdict(),
                ProveVerdict::Proved,
                "positive control {name} ({tag}) MUST Prove! obs={:?} failures={:?}",
                p.trust_ledger.obligations,
                p.trust_ledger.failures
            );
        }
    }
}
