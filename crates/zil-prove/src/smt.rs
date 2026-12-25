//! SMT-LIB2 solver driver (`z3` / `cvc5`) with graded anti-vacuity checks and
//! `--strict` Alethe proof-object verification.

use crate::alethe::{AletheCheckReport, verify_alethe_proof};
use std::io::Write;
use std::process::{Command, Stdio};
use zil_syntax::formal::{FormalBinOp, FormalExpr, FormalUnOp};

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
    // Step 1: Graded anti-vacuity check `SAT(H)`.
    let vacuity = if vc.hypotheses.is_empty() {
        VacuityStatus::Satisfiable
    } else {
        match run_solver_raw(solver, &vc.render_premise_script(), &[]) {
            Ok(out) => match parse_sat_line(&out) {
                SatStatus::Sat => VacuityStatus::Satisfiable,
                SatStatus::Unsat => {
                    if vc.allow_vacuous {
                        VacuityStatus::Satisfiable
                    } else {
                        VacuityStatus::Vacuous
                    }
                }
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
                            Err(e) => VcResult {
                                name: vc.name.clone(),
                                vacuity,
                                conclusion: SatStatus::Unsat,
                                counterexample: None,
                                alethe_report: None,
                                error: Some(format!(
                                    "--strict Alethe proof check failed for `{}`: {}",
                                    vc.name, e.message
                                )),
                            },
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

fn smt_sort_for_ty(ty: &str) -> &'static str {
    if ty == "bool" {
        "Bool"
    } else if ty.starts_with("Seq<") {
        "(Seq Int)"
    } else {
        "Int"
    }
}

/// Renders a named `FormalExpr` directly to an SMT-LIB2 term string.
pub fn encode_formal_expr_smt(expr: &FormalExpr) -> String {
    match expr {
        FormalExpr::Bool(b) => if *b { "true" } else { "false" }.to_owned(),
        FormalExpr::Int(v) => {
            if *v < 0 {
                format!("(- {})", v.unsigned_abs())
            } else {
                v.to_string()
            }
        }
        FormalExpr::Str(s) => format!("\"{}\"", s.replace('"', "\"\"")),
        FormalExpr::Ident(id) => id.clone(),
        FormalExpr::EmptySeq => "(as seq.empty (Seq Int))".to_owned(),
        FormalExpr::ListLit(xs) => {
            if xs.is_empty() {
                "(as seq.empty (Seq Int))".to_owned()
            } else if xs.len() == 1 {
                format!("(seq.unit {})", encode_formal_expr_smt(&xs[0]))
            } else {
                let parts: Vec<String> = xs
                    .iter()
                    .map(|e| format!("(seq.unit {})", encode_formal_expr_smt(e)))
                    .collect();
                format!("(seq.++ {})", parts.join(" "))
            }
        }
        FormalExpr::Unary { op, expr } => {
            let inner = encode_formal_expr_smt(expr);
            match op {
                FormalUnOp::Not => format!("(not {inner})"),
                FormalUnOp::Neg => format!("(- {inner})"),
            }
        }
        FormalExpr::Binary { op, lhs, rhs } => {
            let l = encode_formal_expr_smt(lhs);
            let r = encode_formal_expr_smt(rhs);
            match op {
                FormalBinOp::Add => format!("(+ {l} {r})"),
                FormalBinOp::Sub => format!("(- {l} {r})"),
                FormalBinOp::Mul => format!("(* {l} {r})"),
                FormalBinOp::Div => smt_trunc_div(&l, &r),
                FormalBinOp::Mod => smt_trunc_rem(&l, &r),
                FormalBinOp::Concat => format!("(seq.++ {l} {r})"),
                FormalBinOp::Eq => format!("(= {l} {r})"),
                FormalBinOp::Ne => format!("(not (= {l} {r}))"),
                FormalBinOp::Lt => format!("(< {l} {r})"),
                FormalBinOp::Le => format!("(<= {l} {r})"),
                FormalBinOp::Gt => format!("(> {l} {r})"),
                FormalBinOp::Ge => format!("(>= {l} {r})"),
                FormalBinOp::And => format!("(and {l} {r})"),
                FormalBinOp::Or => format!("(or {l} {r})"),
                FormalBinOp::Implies => format!("(=> {l} {r})"),
                FormalBinOp::Iff => format!("(= {l} {r})"),
            }
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => format!(
            "(ite {} {} {})",
            encode_formal_expr_smt(cond),
            encode_formal_expr_smt(then_br),
            encode_formal_expr_smt(else_br)
        ),
        FormalExpr::Field { base, name } => {
            let b = encode_formal_expr_smt(base);
            format!("{b}_{name}")
        }
        FormalExpr::Deref(base) => encode_formal_expr_smt(base),
        FormalExpr::Index { base, index } => format!(
            "(seq.nth {} {})",
            encode_formal_expr_smt(base),
            encode_formal_expr_smt(index)
        ),
        FormalExpr::Slice { base, start, end } => {
            let b = encode_formal_expr_smt(base);
            let s = start
                .as_ref()
                .map(|x| encode_formal_expr_smt(x))
                .unwrap_or_else(|| "0".to_owned());
            let len = match end {
                Some(e) => format!("(- {} {s})", encode_formal_expr_smt(e)),
                None => format!("(- (seq.len {b}) {s})"),
            };
            format!("(seq.extract {b} {s} {len})")
        }
        FormalExpr::Call { callee, args } => {
            if args.is_empty() {
                callee.clone()
            } else {
                let rendered: Vec<String> = args.iter().map(encode_formal_expr_smt).collect();
                format!("({callee} {})", rendered.join(" "))
            }
        }
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => {
            let r = encode_formal_expr_smt(receiver);
            match method.as_str() {
                "len" => format!("(seq.len {r})"),
                "seq" | "view" => r,
                "is_prefix_of" if args.len() == 1 => {
                    format!("(seq.prefixof {r} {})", encode_formal_expr_smt(&args[0]))
                }
                _ => {
                    let mut all = vec![r];
                    all.extend(args.iter().map(encode_formal_expr_smt));
                    format!("({method} {})", all.join(" "))
                }
            }
        }
        FormalExpr::Old(inner) => format!("old_{}", encode_formal_expr_smt(inner)),
        FormalExpr::Final(inner) => format!("final_{}", encode_formal_expr_smt(inner)),
        FormalExpr::Contribution(inner) => format!("contrib_{}", encode_formal_expr_smt(inner)),
        FormalExpr::Lambda { .. } => "__unsupported_lambda".to_owned(),
        FormalExpr::Quant {
            kind,
            var,
            ty,
            body,
        } => {
            let q = match kind {
                zil_syntax::formal::FormalQuant::Forall => "forall",
                zil_syntax::formal::FormalQuant::Exists => "exists",
            };
            let sort = smt_sort_for_ty(ty);
            format!("({q} (({var} {sort})) {})", encode_formal_expr_smt(body))
        }
    }
}

/// Fail-closed SMT-LIB2 encoder for formal expressions: NEVER silently lowers unsupported
/// forms (such as bare lambdas) to `"true"`; returns `Err(reason)` instead so callers record
/// `ObligationStatus::Unsupported`.
pub fn try_encode_formal_expr_smt(expr: &FormalExpr) -> Result<String, String> {
    match expr {
        FormalExpr::Bool(b) => Ok(if *b { "true" } else { "false" }.to_owned()),
        FormalExpr::Int(v) => {
            if *v < 0 {
                Ok(format!("(- {})", v.unsigned_abs()))
            } else {
                Ok(v.to_string())
            }
        }
        FormalExpr::Str(s) => Ok(format!("\"{}\"", s.replace('"', "\"\""))),
        FormalExpr::Ident(s) => Ok(s.clone()),
        FormalExpr::EmptySeq => Ok("(as seq.empty (Seq Int))".to_owned()),
        FormalExpr::ListLit(xs) => {
            if xs.is_empty() {
                Ok("(as seq.empty (Seq Int))".to_owned())
            } else if xs.len() == 1 {
                Ok(format!(
                    "(seq.unit {})",
                    try_encode_formal_expr_smt(&xs[0])?
                ))
            } else {
                let mut parts = Vec::with_capacity(xs.len());
                for x in xs {
                    parts.push(format!("(seq.unit {})", try_encode_formal_expr_smt(x)?));
                }
                Ok(format!("(seq.++ {})", parts.join(" ")))
            }
        }
        FormalExpr::Unary { op, expr } => {
            let inner = try_encode_formal_expr_smt(expr)?;
            match op {
                FormalUnOp::Not => Ok(format!("(not {inner})")),
                FormalUnOp::Neg => Ok(format!("(- {inner})")),
            }
        }
        FormalExpr::Binary { op, lhs, rhs } => {
            let l = try_encode_formal_expr_smt(lhs)?;
            let r = try_encode_formal_expr_smt(rhs)?;
            Ok(match op {
                FormalBinOp::Add => format!("(+ {l} {r})"),
                FormalBinOp::Sub => format!("(- {l} {r})"),
                FormalBinOp::Mul => format!("(* {l} {r})"),
                FormalBinOp::Div => smt_trunc_div(&l, &r),
                FormalBinOp::Mod => smt_trunc_rem(&l, &r),
                FormalBinOp::Concat => format!("(seq.++ {l} {r})"),
                FormalBinOp::Eq => format!("(= {l} {r})"),
                FormalBinOp::Ne => format!("(not (= {l} {r}))"),
                FormalBinOp::Lt => format!("(< {l} {r})"),
                FormalBinOp::Le => format!("(<= {l} {r})"),
                FormalBinOp::Gt => format!("(> {l} {r})"),
                FormalBinOp::Ge => format!("(>= {l} {r})"),
                FormalBinOp::And => format!("(and {l} {r})"),
                FormalBinOp::Or => format!("(or {l} {r})"),
                FormalBinOp::Implies => format!("(=> {l} {r})"),
                FormalBinOp::Iff => format!("(= {l} {r})"),
            })
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => Ok(format!(
            "(ite {} {} {})",
            try_encode_formal_expr_smt(cond)?,
            try_encode_formal_expr_smt(then_br)?,
            try_encode_formal_expr_smt(else_br)?
        )),
        FormalExpr::Field { base, name } => {
            Ok(format!("{}_{name}", try_encode_formal_expr_smt(base)?))
        }
        FormalExpr::Deref(base) => try_encode_formal_expr_smt(base),
        FormalExpr::Index { base, index } => Ok(format!(
            "(seq.nth {} {})",
            try_encode_formal_expr_smt(base)?,
            try_encode_formal_expr_smt(index)?
        )),
        FormalExpr::Slice { base, start, end } => {
            let b = try_encode_formal_expr_smt(base)?;
            let s = match start {
                Some(x) => try_encode_formal_expr_smt(x)?,
                None => "0".to_owned(),
            };
            let len = match end {
                Some(e) => format!("(- {} {s})", try_encode_formal_expr_smt(e)?),
                None => format!("(- (seq.len {b}) {s})"),
            };
            Ok(format!("(seq.extract {b} {s} {len})"))
        }
        FormalExpr::Call { callee, args } => {
            if args.is_empty() {
                Ok(callee.clone())
            } else {
                let mut rendered = Vec::with_capacity(args.len());
                for a in args {
                    rendered.push(try_encode_formal_expr_smt(a)?);
                }
                Ok(format!("({callee} {})", rendered.join(" ")))
            }
        }
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => {
            let r = try_encode_formal_expr_smt(receiver)?;
            match method.as_str() {
                "len" if args.is_empty() => Ok(format!("(seq.len {r})")),
                "seq" | "view" if args.is_empty() => Ok(r),
                "is_prefix_of" if args.len() == 1 => Ok(format!(
                    "(seq.prefixof {r} {})",
                    try_encode_formal_expr_smt(&args[0])?
                )),
                _ => Err(format!(
                    "unsupported method call `.{method}(...)` in SMT expression lowering"
                )),
            }
        }
        FormalExpr::Old(inner) => Ok(format!("old_{}", try_encode_formal_expr_smt(inner)?)),
        FormalExpr::Final(inner) => Ok(format!("final_{}", try_encode_formal_expr_smt(inner)?)),
        FormalExpr::Contribution(inner) => {
            Ok(format!("contrib_{}", try_encode_formal_expr_smt(inner)?))
        }
        FormalExpr::Lambda { .. } => {
            Err("lambda expression cannot be directly lowered to an SMT term".to_owned())
        }
        FormalExpr::Quant {
            kind,
            var,
            ty,
            body,
        } => {
            let q = match kind {
                zil_syntax::formal::FormalQuant::Forall => "forall",
                zil_syntax::formal::FormalQuant::Exists => "exists",
            };
            let sort = smt_sort_for_ty(ty);
            let b = try_encode_formal_expr_smt(body)?;
            Ok(format!("({q} (({var} {sort})) {b})"))
        }
    }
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
    }
}
