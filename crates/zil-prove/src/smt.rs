//! SMT-LIB2 solver driver (`z3` / `cvc5`) with graded anti-vacuity checks and
//! `--strict` Alethe proof-object verification.

use crate::alethe::{AletheCheckReport, verify_alethe_proof};
use std::io::Write;
use std::process::{Command, Stdio};
use zil_syntax::formal::FormalExpr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmtSolver {
    Z3,
    Cvc5,
}

impl SmtSolver {
    pub fn binary(self) -> &'static str {
        match self {
            SmtSolver::Z3 => "z3",
            SmtSolver::Cvc5 => "cvc5",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            SmtSolver::Z3 => "z3",
            SmtSolver::Cvc5 => "cvc5",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SatStatus {
    Sat,
    Unsat,
    Unknown,
}

/// Graded anti-vacuity verdict (never conflates `Unknown` with `Sat` or `Unsat`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VacuityStatus {
    /// `SAT(H)` confirmed — premises are genuinely reachable.
    Satisfiable,
    /// `UNSAT(H)` — premises are contradictory (vacuous specification!).
    Vacuous,
    /// Solver returned `unknown` on `H` (warn in normal mode, reject in `--strict`).
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VcResult {
    pub name: String,
    pub vacuity: VacuityStatus,
    pub conclusion: SatStatus,
    pub counterexample: Option<String>,
    pub alethe_report: Option<AletheCheckReport>,
    pub error: Option<String>,
}

impl VcResult {
    pub fn is_proved(&self, strict: bool) -> bool {
        if self.error.is_some() || self.conclusion != SatStatus::Unsat {
            return false;
        }
        match self.vacuity {
            VacuityStatus::Satisfiable => !strict || self.alethe_report.is_some(),
            VacuityStatus::Vacuous => false,
            VacuityStatus::Unknown => !strict,
        }
    }
}

/// One self-contained SMT-LIB2 verification condition (`declarations`, `hypotheses`, `goal`).
#[derive(Clone, Debug)]
pub struct SmtVc {
    pub name: String,
    pub logic: String,
    pub declarations: Vec<String>,
    pub hypotheses: Vec<String>,
    pub conclusion: String,
    /// Explicit opt-in for specs whose precondition is intentionally `requires false`.
    pub allow_vacuous: bool,
}

impl SmtVc {
    pub fn effective_logic(&self) -> &str {
        let has_quant = self.conclusion.contains("(forall ")
            || self.conclusion.contains("(exists ")
            || self
                .hypotheses
                .iter()
                .any(|h| h.contains("(forall ") || h.contains("(exists "));
        if has_quant { "ALL" } else { &self.logic }
    }

    pub fn render_premise_script(&self) -> String {
        let mut s = format!("(set-logic {})\n", self.effective_logic());
        for d in &self.declarations {
            s.push_str(d);
            s.push('\n');
        }
        for h in &self.hypotheses {
            s.push_str("(assert ");
            s.push_str(h);
            s.push_str(")\n");
        }
        s.push_str("(check-sat)\n");
        s
    }

    pub fn render_refutation_script(&self, produce_proofs: bool, get_model: bool) -> String {
        let mut s = String::new();
        if produce_proofs {
            s.push_str("(set-option :produce-proofs true)\n");
        }
        s.push_str(&format!("(set-logic {})\n", self.effective_logic()));
        for d in &self.declarations {
            s.push_str(d);
            s.push('\n');
        }
        for h in &self.hypotheses {
            s.push_str("(assert ");
            s.push_str(h);
            s.push_str(")\n");
        }
        s.push_str("(assert (not ");
        s.push_str(&self.conclusion);
        s.push_str("))\n(check-sat)\n");
        if produce_proofs {
            s.push_str("(get-proof)\n");
        }
        if get_model {
            s.push_str("(get-model)\n");
        }
        s
    }
}

fn run_solver_raw(solver: SmtSolver, script: &str, extra_args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new(solver.binary());
    match solver {
        SmtSolver::Z3 => {
            cmd.arg("-in").arg("-T:10");
        }
        SmtSolver::Cvc5 => {
            cmd.arg("--lang=smt2").arg("--tlimit=10000");
        }
    }
    for a in extra_args {
        cmd.arg(a);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to launch SMT solver `{}`: {e}", solver.binary()))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(script.as_bytes())
            .map_err(|e| format!("failed to write SMT script: {e}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("failed waiting on SMT solver: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let sat_line = parse_sat_line(&stdout);
    let has_pre_result_error = stdout
        .lines()
        .take_while(|l| {
            let t = l.trim();
            t != "sat" && t != "unsat" && t != "unknown"
        })
        .chain(stderr.lines())
        .find(|l| l.trim_start().starts_with("(error "));
    if let Some(err_line) = has_pre_result_error {
        return Err(format!(
            "solver `{}` reported SMT-LIB error: {}",
            solver.binary(),
            err_line.trim()
        ));
    }
    if sat_line == SatStatus::Unsat
        && let Some(err_line) = stdout
            .lines()
            .find(|l| l.trim_start().starts_with("(error "))
    {
        return Err(format!(
            "solver `{}` reported SMT-LIB error after unsat: {}",
            solver.binary(),
            err_line.trim()
        ));
    }
    if stdout.trim().is_empty() && !output.status.success() {
        return Err(format!(
            "solver `{}` failed: {}",
            solver.binary(),
            stderr.trim()
        ));
    }
    Ok(stdout)
}

fn parse_sat_line(out: &str) -> SatStatus {
    for line in out.lines() {
        let t = line.trim();
        if t == "sat" {
            return SatStatus::Sat;
        }
        if t == "unsat" {
            return SatStatus::Unsat;
        }
        if t == "unknown" {
            return SatStatus::Unknown;
        }
    }
    SatStatus::Unknown
}

/// Checks one verification condition with graded anti-vacuity (`SAT(H)` + `UNSAT(H ∧ ¬C)`).
/// When `strict == true`, uses `cvc5 --produce-proofs --proof-format-mode=alethe` and
/// independently verifies the emitted Alethe proof object!
pub fn check_vc(vc: &SmtVc, solver: SmtSolver, strict: bool) -> VcResult {
    // Step 1: Graded anti-vacuity check `SAT(H)` (required whenever `allow_vacuous == false`).
    // When `allow_vacuous == true` (path-conditioned CFG branch VCs where infeasible branches are
    // legitimately vacuous), both `Sat` and `Unsat` map to `Satisfiable`, so spawning a separate
    // premise-only solver process is pure overhead.
    let vacuity = if vc.hypotheses.is_empty() || vc.allow_vacuous {
        VacuityStatus::Satisfiable
    } else {
        match run_solver_raw(solver, &vc.render_premise_script(), &[]) {
            Ok(out) => match parse_sat_line(&out) {
                SatStatus::Sat => VacuityStatus::Satisfiable,
                SatStatus::Unsat => VacuityStatus::Vacuous,
                SatStatus::Unknown => VacuityStatus::Unknown,
            },
            Err(e) => {
                return VcResult {
                    name: vc.name.clone(),
                    vacuity: VacuityStatus::Unknown,
                    conclusion: SatStatus::Unknown,
                    counterexample: None,
                    alethe_report: None,
                    error: Some(e),
                };
            }
        }
    };

    if vacuity == VacuityStatus::Vacuous {
        return VcResult {
            name: vc.name.clone(),
            vacuity,
            conclusion: SatStatus::Unsat,
            counterexample: None,
            alethe_report: None,
            error: Some(format!(
                "vacuous VC `{}`: premises are unsatisfiable (UNSAT(H))",
                vc.name
            )),
        };
    }

    // Step 2: Check `UNSAT(H ∧ ¬C)`.
    if strict {
        let script = vc.render_refutation_script(true, false);
        match run_solver_raw(
            SmtSolver::Cvc5,
            &script,
            &["--produce-proofs", "--proof-format-mode=alethe"],
        ) {
            Ok(out) => {
                let status = parse_sat_line(&out);
                match status {
                    SatStatus::Unsat => {
                        let mut expected_asserts = vc.hypotheses.clone();
                        expected_asserts.push(format!("(not {})", vc.conclusion));
                        match verify_alethe_proof(&out, &expected_asserts) {
                            Ok(report) => VcResult {
                                name: vc.name.clone(),
                                vacuity,
                                conclusion: SatStatus::Unsat,
                                counterexample: None,
                                alethe_report: Some(report),
                                error: None,
                            },
                            Err(e) => {
                                // If cvc5's default arithmetic equality preprocessor emitted an
                                // unverified `:rule hole`, retry once with `--no-arith-rewrite-equalities`
                                // so cvc5 emits a real Farkas (`la_generic`) proof, then STILL enforce
                                // full independent hole-free Alethe verification!
                                if e.message.contains(":rule hole")
                                    && let Ok(out2) = run_solver_raw(
                                        SmtSolver::Cvc5,
                                        &script,
                                        &[
                                            "--produce-proofs",
                                            "--proof-format-mode=alethe",
                                            "--no-arith-rewrite-equalities",
                                        ],
                                    )
                                    && parse_sat_line(&out2) == SatStatus::Unsat
                                    && let Ok(report2) =
                                        verify_alethe_proof(&out2, &expected_asserts)
                                {
                                    return VcResult {
                                        name: vc.name.clone(),
                                        vacuity,
                                        conclusion: SatStatus::Unsat,
                                        counterexample: None,
                                        alethe_report: Some(report2),
                                        error: None,
                                    };
                                }
                                VcResult {
                                    name: vc.name.clone(),
                                    vacuity,
                                    conclusion: SatStatus::Unsat,
                                    counterexample: None,
                                    alethe_report: None,
                                    error: Some(format!(
                                        "--strict Alethe proof check failed for `{}`: {}",
                                        vc.name, e.message
                                    )),
                                }
                            }
                        }
                    }
                    SatStatus::Sat => {
                        let ce_script = vc.render_refutation_script(false, true);
                        let ce =
                            run_solver_raw(SmtSolver::Cvc5, &ce_script, &["--produce-models"]).ok();
                        VcResult {
                            name: vc.name.clone(),
                            vacuity,
                            conclusion: SatStatus::Sat,
                            counterexample: ce,
                            alethe_report: None,
                            error: None,
                        }
                    }
                    SatStatus::Unknown => VcResult {
                        name: vc.name.clone(),
                        vacuity,
                        conclusion: SatStatus::Unknown,
                        counterexample: None,
                        alethe_report: None,
                        error: Some(format!("cvc5 returned unknown for `{}`", vc.name)),
                    },
                }
            }
            Err(e) => VcResult {
                name: vc.name.clone(),
                vacuity,
                conclusion: SatStatus::Unknown,
                counterexample: None,
                alethe_report: None,
                error: Some(e),
            },
        }
    } else {
        let script = vc.render_refutation_script(false, false);
        match run_solver_raw(solver, &script, &[]) {
            Ok(out) => {
                let status = parse_sat_line(&out);
                let ce = if status == SatStatus::Sat {
                    let extra = match solver {
                        SmtSolver::Z3 => &[][..],
                        SmtSolver::Cvc5 => &["--produce-models"][..],
                    };
                    run_solver_raw(solver, &vc.render_refutation_script(false, true), extra).ok()
                } else {
                    None
                };
                VcResult {
                    name: vc.name.clone(),
                    vacuity,
                    conclusion: status,
                    counterexample: ce,
                    alethe_report: None,
                    error: None,
                }
            }
            Err(e) => VcResult {
                name: vc.name.clone(),
                vacuity,
                conclusion: SatStatus::Unknown,
                counterexample: None,
                alethe_report: None,
                error: Some(e),
            },
        }
    }
}

/// Exact ZIL integer division (truncation toward zero, matching `zil-interp/src/arith.rs`).
/// Matches `-3 / 2 == -1`, `3 / -2 == -1`, `-3 / -2 == 1` (unlike SMT Euclidean `div`).
pub fn smt_trunc_div(l: &str, r: &str) -> String {
    format!(
        "(ite (>= {l} 0) (ite (> {r} 0) (div {l} {r}) (- (div {l} (- {r})))) (ite (> {r} 0) (- (div (- {l}) {r})) (div (- {l}) (- {r}))))"
    )
}

/// Exact ZIL integer remainder of the truncated quotient (`a - b * trunc_div(a, b)`).
/// Matches `-3 % 2 == -1`, `3 % -2 == 1`, `-3 % -2 == -1`, `i64::MIN % -1 == 0`.
pub fn smt_trunc_rem(l: &str, r: &str) -> String {
    let q = smt_trunc_div(l, r);
    format!("(- {l} (* {r} {q}))")
}

/// Exact ZIL wrapping arithmetic modulo `2^N` (matching `zil-interp/src/arith.rs` `wrap`).
pub fn smt_wrap_int(expr: &str, ty: zil_ir::body::IntTy) -> String {
    let bits = ty.bits(64);
    let modulus = 1u128 << bits;
    if ty.signed() {
        let half = 1u128 << (bits - 1);
        format!("(- (mod (+ {expr} {half}) {modulus}) {half})")
    } else {
        format!("(mod {expr} {modulus})")
    }
}

/// Fail-closed SMT-LIB2 encoder delegating directly to the single unified typed encoder
/// [`crate::expr::eval_standalone_formal_expr`] (including exact machine integer quantifier bounds).
pub fn try_encode_formal_expr_smt(expr: &FormalExpr) -> Result<String, String> {
    crate::expr::eval_standalone_formal_expr(expr)
}

/// Renders a standalone `FormalExpr` to an SMT-LIB2 term via the unified typed encoder
/// [`crate::expr::eval_standalone_formal_expr`]. Unsupported constructs fail closed to
/// an undeclared error symbol rather than `"true"`.
pub fn encode_formal_expr_smt(expr: &FormalExpr) -> String {
    crate::expr::eval_standalone_formal_expr(expr)
        .unwrap_or_else(|_| "__unsupported_formal_expr".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_cvc5_alethe_proves_sequence_associativity_and_catches_vacuity() {
        let vc = SmtVc {
            name: "seq_assoc_strict".to_owned(),
            logic: "QF_SLIA".to_owned(),
            declarations: vec![
                "(declare-const d (Seq Int))".to_owned(),
                "(declare-const b (Seq Int))".to_owned(),
                "(declare-const x Int)".to_owned(),
            ],
            hypotheses: vec!["(>= (seq.len d) 0)".to_owned()],
            conclusion: "(= (seq.++ d (seq.++ b (seq.unit x))) (seq.++ (seq.++ d b) (seq.unit x)))"
                .to_owned(),
            allow_vacuous: false,
        };
        let res = check_vc(&vc, SmtSolver::Cvc5, true);
        assert!(res.is_proved(true), "strict Alethe proof failed: {res:?}");
        let rep = res.alethe_report.expect("Alethe report present");
        assert!(rep.steps >= 1);

        // Vacuous premises MUST be rejected.
        let vacuous = SmtVc {
            name: "vacuous_test".to_owned(),
            logic: "QF_LIA".to_owned(),
            declarations: vec!["(declare-const x Int)".to_owned()],
            hypotheses: vec!["(and (> x 0) (< x 0))".to_owned()],
            conclusion: "(= 1 2)".to_owned(),
            allow_vacuous: false,
        };
        let vres = check_vc(&vacuous, SmtSolver::Z3, false);
        assert_eq!(vres.vacuity, VacuityStatus::Vacuous);
        assert!(!vres.is_proved(false));

        // SMT-LIB2 sort errors MUST fail closed on both z3 and cvc5 --strict (never silently unsat!).
        let bad_sort = SmtVc {
            name: "sort_error_test".to_owned(),
            logic: "QF_SLIA".to_owned(),
            declarations: vec!["(declare-const s Int)".to_owned()],
            hypotheses: vec!["(= (seq.nth s 0) 1)".to_owned()],
            conclusion: "(= 1 1)".to_owned(),
            allow_vacuous: true,
        };
        let z3_err = check_vc(&bad_sort, SmtSolver::Z3, false);
        assert!(
            !z3_err.is_proved(false),
            "z3 sort error must fail closed: {z3_err:?}"
        );
        assert!(z3_err.error.is_some());
        let cvc5_err = check_vc(&bad_sort, SmtSolver::Cvc5, true);
        assert!(
            !cvc5_err.is_proved(true),
            "cvc5 --strict sort error must fail closed: {cvc5_err:?}"
        );
        assert!(cvc5_err.error.is_some());
    }
}
