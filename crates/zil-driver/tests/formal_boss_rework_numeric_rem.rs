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
    prove_source,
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

    // 4. Cache encoder & semantic versions bumped to invalidate stale Rem proofs!
    const {
        assert!(PROOF_ENCODER_VERSION >= 2);
        assert!(PROOF_SEMANTIC_VERSION >= 2);
    }
}
