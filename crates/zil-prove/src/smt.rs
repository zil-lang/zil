//! SMT-LIB2 solver driver (`z3` / `cvc5`) with graded anti-vacuity checks and
//! `--strict` Alethe proof-object verification.

use crate::alethe::{AletheCheckReport, verify_alethe_proof_checked};
use crate::ledger::ProofPolicy;
use crate::reuse::{
    CachedProofArtifact, PROOF_ENCODER_VERSION, PROOF_KERNEL_VERSION, ProofCacheKey, ProofGoalKey,
    ProofOrigin, ProofReuseCache, ProofReuseStats, ProofValueContext, canonical_premise_fp,
    canonical_vc_fp, expected_asserts_fp, normalize_pointer_width, premise_cache_key,
};
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use zil_base::Fingerprint;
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

/// Lazily queries and caches the live SMT solver version string once per process so
/// upgrading `z3` or `cvc5` invalidates session `SmtTrusted` and `SAT(H)` caches.
pub fn live_solver_version(solver: SmtSolver) -> &'static str {
    static Z3_VERSION: OnceLock<String> = OnceLock::new();
    static CVC5_VERSION: OnceLock<String> = OnceLock::new();
    let slot = match solver {
        SmtSolver::Z3 => &Z3_VERSION,
        SmtSolver::Cvc5 => &CVC5_VERSION,
    };
    slot.get_or_init(|| {
        let fallback = format!("{}-unavailable", solver.binary());
        zil_base::telemetry::record_external_solver_invocation();
        let Ok(out) = Command::new(solver.binary()).arg("--version").output() else {
            return fallback;
        };
        let stdout = String::from_utf8_lossy(&out.stdout);
        if let Some(line) = stdout.lines().map(str::trim).find(|l| !l.is_empty()) {
            return line.to_owned();
        }
        let stderr = String::from_utf8_lossy(&out.stderr);
        if let Some(line) = stderr.lines().map(str::trim).find(|l| !l.is_empty()) {
            return line.to_owned();
        }
        fallback
    })
    .as_str()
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
    /// Exact byte length of the independently verified Alethe certificate (0 if none).
    pub alethe_certificate_bytes: usize,
    /// Wall-clock milliseconds spent inside the independent Alethe checker (0 if none).
    pub alethe_replay_ms: u64,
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

    /// Strict policy-aware check:
    /// - `StrictLean` is NEVER satisfied by an SMT-only `VcResult` (even with Alethe).
    /// - `StrictHybrid` requires `SAT(H)` + `UNSAT(H ∧ ¬C)` + verified Alethe proof object
    ///   (non-strict Z3 verdicts NEVER satisfy `StrictHybrid`!).
    pub fn is_proved_for_policy(&self, policy: ProofPolicy) -> bool {
        match policy {
            ProofPolicy::StrictLean => false,
            ProofPolicy::StrictHybrid => self.is_proved(true),
            ProofPolicy::Auto | ProofPolicy::Smt | ProofPolicy::Lean | ProofPolicy::Bounded => {
                self.is_proved(false)
            }
        }
    }

    /// Machine-readable classification of why this VC was not proved.
    pub fn failure_kind(&self) -> crate::ledger::FailureKind {
        use crate::ledger::FailureKind;
        if self.vacuity == VacuityStatus::Vacuous {
            return FailureKind::VacuousPremise;
        }
        if self.conclusion == SatStatus::Sat && self.error.is_none() {
            return FailureKind::Counterexample;
        }
        if self.conclusion == SatStatus::Unsat && self.error.is_some() {
            return FailureKind::ProofCheckRejected;
        }
        if let Some(err) = &self.error {
            if err.contains("returned unknown")
                || err.contains("timed out")
                || err.contains("timeout")
            {
                return FailureKind::TruncatedOrUnknown;
            }
            if err.contains("failed to launch SMT solver") {
                return FailureKind::ToolUnavailable;
            }
            if err.contains("unsupported formal expression") {
                return FailureKind::SpecOrInputError;
            }
            return FailureKind::SolverError;
        }
        FailureKind::TruncatedOrUnknown
    }
}

/// Scans an SMT-LIB2 S-expression string to detect non-linear integer arithmetic:
/// - `(div a b)` or `(mod a b)` where divisor `b` is NOT a ground integer literal constant;
/// - `(* a b ...)` where 2 or more operands are NOT ground integer literal constants.
///
/// Linear forms like `(* x 2)`, `(div x 4)`, and `(mod x 256)` return `false` so VCs stay
/// in fast `QF_LIA` when possible.
pub(crate) fn smt_term_uses_nonlinear_int(s: &str) -> bool {
    if !s.contains("(div ") && !s.contains("(mod ") && !s.contains("(* ") {
        return false;
    }
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    fn skip_ws(b: &[u8], mut p: usize) -> usize {
        while p < b.len() && b[p].is_ascii_whitespace() {
            p += 1;
        }
        p
    }

    fn scan_sexpr_end(b: &[u8], start: usize) -> usize {
        if start >= b.len() {
            return start;
        }
        if b[start] != b'(' {
            let mut p = start;
            while p < b.len() && !b[p].is_ascii_whitespace() && b[p] != b')' && b[p] != b'(' {
                p += 1;
            }
            return p;
        }
        let mut depth = 0usize;
        let mut p = start;
        while p < b.len() {
            match b[p] {
                b'(' => depth += 1,
                b')' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return p + 1;
                    }
                }
                _ => {}
            }
            p += 1;
        }
        b.len()
    }

    while i < len {
        if bytes[i] == b'(' {
            let head_start = skip_ws(bytes, i + 1);
            let mut head_end = head_start;
            while head_end < len
                && !bytes[head_end].is_ascii_whitespace()
                && bytes[head_end] != b')'
                && bytes[head_end] != b'('
            {
                head_end += 1;
            }
            let head = &s[head_start..head_end];
            let is_div_or_mod = head == "div" || head == "mod";
            let is_mul = head.len() == 1 && head.as_bytes()[0] == b'*';
            if is_div_or_mod || is_mul {
                let mut args: Vec<&str> = Vec::new();
                let mut cur = skip_ws(bytes, head_end);
                while cur < len && bytes[cur] != b')' {
                    let end = scan_sexpr_end(bytes, cur);
                    if end <= cur {
                        break;
                    }
                    args.push(&s[cur..end]);
                    cur = skip_ws(bytes, end);
                }
                if is_div_or_mod {
                    if let Some(divisor) = args.get(1)
                        && crate::numeric_ops::parse_smt_int_const(divisor).is_none()
                    {
                        return true;
                    }
                } else {
                    let non_const = args
                        .iter()
                        .filter(|a| crate::numeric_ops::parse_smt_int_const(a).is_none())
                        .count();
                    if non_const >= 2 {
                        return true;
                    }
                }
            }
        }
        i += 1;
    }
    false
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
        if has_quant {
            return "ALL";
        }
        let has_nia = smt_term_uses_nonlinear_int(&self.conclusion)
            || self
                .hypotheses
                .iter()
                .any(|h| smt_term_uses_nonlinear_int(h));
        if has_nia {
            return match self.logic.as_str() {
                "QF_LIA" | "QF_IDL" | "QF_UF" => "QF_NIA",
                "QF_SLIA" => "ALL",
                other => other,
            };
        }
        &self.logic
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

    /// Counts real non-empty lines of the rendered SMT-LIB2 refutation script
    /// (without any constant per-VC bias or Alethe proof step conflation).
    pub fn generated_smt_lines(&self, produce_proofs: bool) -> usize {
        self.render_refutation_script(produce_proofs, false)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .count()
    }
}

std::thread_local! {
    static GENERATED_VC_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static GENERATED_SMT_LINES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static ALETHE_CERT_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static ALETHE_REPLAY_MS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct VcMetricCounts {
    pub generated_vc_count: usize,
    pub generated_smt_lines: usize,
    pub alethe_certificate_bytes: usize,
    pub alethe_replay_ms: u64,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct VcMetricScope {
    start_vcs: usize,
    start_lines: usize,
    start_cert_bytes: usize,
    start_replay_ms: u64,
}

impl VcMetricScope {
    pub(crate) fn begin() -> Self {
        Self {
            start_vcs: GENERATED_VC_COUNT.with(std::cell::Cell::get),
            start_lines: GENERATED_SMT_LINES.with(std::cell::Cell::get),
            start_cert_bytes: ALETHE_CERT_BYTES.with(std::cell::Cell::get),
            start_replay_ms: ALETHE_REPLAY_MS.with(std::cell::Cell::get),
        }
    }

    pub(crate) fn elapsed(&self) -> VcMetricCounts {
        VcMetricCounts {
            generated_vc_count: GENERATED_VC_COUNT
                .with(std::cell::Cell::get)
                .saturating_sub(self.start_vcs),
            generated_smt_lines: GENERATED_SMT_LINES
                .with(std::cell::Cell::get)
                .saturating_sub(self.start_lines),
            alethe_certificate_bytes: ALETHE_CERT_BYTES
                .with(std::cell::Cell::get)
                .saturating_sub(self.start_cert_bytes),
            alethe_replay_ms: ALETHE_REPLAY_MS
                .with(std::cell::Cell::get)
                .saturating_sub(self.start_replay_ms),
        }
    }
}

#[inline]
fn record_generated_vc(smt_lines: usize) {
    GENERATED_VC_COUNT.with(|c| c.set(c.get().saturating_add(1)));
    GENERATED_SMT_LINES.with(|c| c.set(c.get().saturating_add(smt_lines)));
}

#[inline]
fn record_alethe_cert_metric(cert_bytes: usize, replay_ms: u64) {
    ALETHE_CERT_BYTES.with(|c| c.set(c.get().saturating_add(cert_bytes)));
    ALETHE_REPLAY_MS.with(|c| c.set(c.get().saturating_add(replay_ms)));
}

#[inline]
fn alethe_certificate_byte_len(proof_output: &str) -> usize {
    let trimmed = proof_output.trim_start();
    if let Some(rest) = trimmed.strip_prefix("unsat") {
        rest.trim().len()
    } else {
        trimmed.trim().len()
    }
}

/// Checks satisfiability of `vc.hypotheses` alone (used for normal-exit reachability disclosure).
pub(crate) fn check_premise_sat(vc: &SmtVc, solver: SmtSolver) -> VacuityStatus {
    match run_solver_raw(solver, &vc.render_premise_script(), &[]) {
        Ok(out) => match parse_sat_line(&out) {
            SatStatus::Sat => VacuityStatus::Satisfiable,
            SatStatus::Unsat => VacuityStatus::Vacuous,
            SatStatus::Unknown => VacuityStatus::Unknown,
        },
        Err(_) => VacuityStatus::Unknown,
    }
}

fn run_solver_raw(solver: SmtSolver, script: &str, extra_args: &[&str]) -> Result<String, String> {
    zil_base::telemetry::record_external_solver_invocation();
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
    if sat_line == SatStatus::Sat
        && script.contains("(get-model)")
        && let Some(err_line) = stdout
            .lines()
            .find(|l| l.trim_start().starts_with("(error "))
    {
        return Err(format!(
            "solver `{}` reported SMT-LIB error during get-model: {}",
            solver.binary(),
            err_line.trim()
        ));
    }
    let allowed_proof_after_sat_exit = output.status.code() == Some(1)
        && sat_line == SatStatus::Sat
        && script.contains("(get-proof)");
    if !output.status.success() && !allowed_proof_after_sat_exit {
        let lower_err = stderr.to_ascii_lowercase();
        let lower_out = stdout.to_ascii_lowercase();
        #[cfg(unix)]
        let sig = {
            use std::os::unix::process::ExitStatusExt;
            output.status.signal()
        };
        #[cfg(not(unix))]
        let sig: Option<i32> = None;
        if let Some(signal) = sig {
            return Err(format!(
                "solver `{}` crashed with signal {signal}: {}",
                solver.binary(),
                stderr.trim()
            ));
        }
        if lower_err.contains("timeout")
            || lower_out.contains("timeout")
            || lower_err.contains("interrupted")
        {
            return Err(format!(
                "solver `{}` timed out (status {:?}): {}",
                solver.binary(),
                output.status.code(),
                stderr.trim()
            ));
        }
        return Err(format!(
            "solver `{}` failed (status {:?}): {}",
            solver.binary(),
            output.status.code(),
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
    let dummy_goal = ProofGoalKey {
        owner_def: String::new(),
        program_point: String::new(),
        obligation_kind: String::new(),
        path_id: String::new(),
        exit_phase: String::new(),
    };
    let (res, _) = check_vc_with_cache(
        vc,
        &dummy_goal,
        Fingerprint::of(b"uncached"),
        64,
        solver,
        strict,
        None,
        None,
    );
    res
}

/// Checks one verification condition with soundness-first proof reuse, trust isolation,
/// live anti-vacuity enforcement on cross-process replay, and full Alethe re-verification.
#[allow(clippy::too_many_arguments)]
pub fn check_vc_with_cache(
    vc: &SmtVc,
    goal: &ProofGoalKey,
    dependency_slice_fp: Fingerprint,
    pointer_width: u32,
    solver: SmtSolver,
    strict: bool,
    cache: Option<&dyn ProofReuseCache>,
    stats: Option<&mut ProofReuseStats>,
) -> (VcResult, ProofOrigin) {
    let ctx = ProofValueContext {
        canonical_vc_fp: canonical_vc_fp(vc),
        premise_fp: canonical_premise_fp(vc),
        pointer_width: normalize_pointer_width(pointer_width),
        solver,
        strict,
        kernel_version: PROOF_KERNEL_VERSION,
        encoder_version: PROOF_ENCODER_VERSION,
        dependency_slice_fp,
    };
    check_vc_with_context(vc, goal, &ctx, cache, stats)
}

/// Checks one verification condition against an explicit [`ProofValueContext`] and optional
/// [`ProofReuseCache`], returning `(VcResult, ProofOrigin)`.
pub fn check_vc_with_context(
    vc: &SmtVc,
    goal: &ProofGoalKey,
    ctx: &ProofValueContext,
    cache: Option<&dyn ProofReuseCache>,
    mut stats: Option<&mut ProofReuseStats>,
) -> (VcResult, ProofOrigin) {
    // Non-strict Z3 is ONLY permitted for non-strict differential checking and NEVER
    // satisfies strict (`StrictHybrid` / `StrictLean`) verification!
    let strict = ctx.strict;
    let solver = if strict { SmtSolver::Cvc5 } else { ctx.solver };
    record_generated_vc(vc.generated_smt_lines(strict));

    if vc.conclusion.contains("__unsupported_formal_expr")
        || vc
            .hypotheses
            .iter()
            .any(|h| h.contains("__unsupported_formal_expr"))
    {
        if let Some(st) = stats.as_deref_mut() {
            st.vc_fresh_solves += 1;
        }
        return (
            VcResult {
                name: vc.name.clone(),
                vacuity: VacuityStatus::Unknown,
                conclusion: SatStatus::Unknown,
                counterexample: None,
                alethe_report: None,
                alethe_certificate_bytes: 0,
                alethe_replay_ms: 0,
                error: Some(format!(
                    "VC `{}` contains unsupported formal expression",
                    vc.name
                )),
            },
            ProofOrigin::Fresh,
        );
    }

    let pointer_width = normalize_pointer_width(ctx.pointer_width);
    let cache_key = ProofCacheKey::from_goal_and_context(goal, ctx);
    let solver_ver = live_solver_version(solver);
    let premise_key = premise_cache_key(ctx.premise_fp, solver, solver_ver, pointer_width);

    let negated_goal = format!("(not {})", vc.conclusion);
    let mut expected_asserts = vc.hypotheses.clone();
    expected_asserts.push(negated_goal.clone());
    let live_expected_asserts_fp = expected_asserts_fp(&expected_asserts);
    let effective_logic = vc.effective_logic();

    // Peek cache first and drain any corrupted wire-blob evictions into telemetry.
    let cache_in_memory_trusted = cache.is_some_and(|c| c.is_in_memory_trusted());
    let cached_hit = cache.and_then(|c| c.get_vc(cache_key));
    if let Some(c) = cache {
        let corrupt = c.take_corrupt_vc_rejections();
        if corrupt > 0
            && let Some(st) = stats.as_deref_mut()
        {
            st.vc_replay_rejections += corrupt;
        }
    }
    let allow_cached_premise_sat = cache_in_memory_trusted
        && cached_hit
            .as_ref()
            .is_none_or(|&(_, in_memory_trusted)| in_memory_trusted);

    // Step 1: Graded anti-vacuity check `SAT(H)`.
    // On untrusted / cross-process caches (`!is_in_memory_trusted()`), NEVER trust `get_premise_sat` —
    // even on a VC cache miss! ALWAYS run the live premise `SAT(H)` check!
    let vacuity = if vc.hypotheses.is_empty() || vc.allow_vacuous {
        VacuityStatus::Satisfiable
    } else if allow_cached_premise_sat
        && let Some(VacuityStatus::Satisfiable) = cache.and_then(|c| c.get_premise_sat(premise_key))
    {
        VacuityStatus::Satisfiable
    } else {
        match run_solver_raw(solver, &vc.render_premise_script(), &[]) {
            Ok(out) => match parse_sat_line(&out) {
                SatStatus::Sat => {
                    if let Some(c) = cache {
                        c.put_premise_sat(premise_key, VacuityStatus::Satisfiable);
                    }
                    VacuityStatus::Satisfiable
                }
                SatStatus::Unsat => VacuityStatus::Vacuous,
                SatStatus::Unknown => VacuityStatus::Unknown,
            },
            Err(e) => {
                if let Some(st) = stats.as_deref_mut() {
                    st.vc_fresh_solves += 1;
                }
                return (
                    VcResult {
                        name: vc.name.clone(),
                        vacuity: VacuityStatus::Unknown,
                        conclusion: SatStatus::Unknown,
                        counterexample: None,
                        alethe_report: None,
                        alethe_certificate_bytes: 0,
                        alethe_replay_ms: 0,
                        error: Some(e),
                    },
                    ProofOrigin::Fresh,
                );
            }
        }
    };

    if vacuity == VacuityStatus::Vacuous {
        if let Some(st) = stats.as_deref_mut() {
            st.vc_fresh_solves += 1;
        }
        return (
            VcResult {
                name: vc.name.clone(),
                vacuity,
                conclusion: SatStatus::Unsat,
                counterexample: None,
                alethe_report: None,
                alethe_certificate_bytes: 0,
                alethe_replay_ms: 0,
                error: Some(format!(
                    "vacuous VC `{}`: premises are unsatisfiable (UNSAT(H))",
                    vc.name
                )),
            },
            ProofOrigin::Fresh,
        );
    }

    // Step 2: Soundness-first replay check on cache hit.
    if let Some((artifact, in_memory_trusted)) = cached_hit {
        if strict {
            match artifact {
                CachedProofArtifact::SmtTrusted { .. } => {
                    // `--strict` MUST NEVER accept an unchecked `SmtTrusted` verdict!
                    if let Some(st) = stats.as_deref_mut() {
                        st.vc_strict_trust_rejections += 1;
                    }
                }
                CachedProofArtifact::AletheProof {
                    proof_text,
                    expected_asserts_fp: cached_asserts_fp,
                    ..
                } => {
                    let t_replay = std::time::Instant::now();
                    if vacuity == VacuityStatus::Satisfiable
                        && cached_asserts_fp == live_expected_asserts_fp
                        && let Ok(report) = verify_alethe_proof_checked(
                            &proof_text,
                            &expected_asserts,
                            &vc.declarations,
                            effective_logic,
                            Some(&negated_goal),
                            vc.allow_vacuous,
                        )
                    {
                        let cert_bytes = alethe_certificate_byte_len(&proof_text);
                        let replay_ms = t_replay.elapsed().as_millis() as u64;
                        record_alethe_cert_metric(cert_bytes, replay_ms);
                        if let Some(st) = stats.as_deref_mut() {
                            st.vc_replayed_alethe += 1;
                        }
                        return (
                            VcResult {
                                name: vc.name.clone(),
                                vacuity,
                                conclusion: SatStatus::Unsat,
                                counterexample: None,
                                alethe_report: Some(report),
                                alethe_certificate_bytes: cert_bytes,
                                alethe_replay_ms: replay_ms,
                                error: None,
                            },
                            ProofOrigin::Replayed,
                        );
                    }
                    // Any hash mismatch, failed Alethe verification, or non-SAT vacuity rejects & evicts!
                    if let Some(st) = stats.as_deref_mut() {
                        st.vc_replay_rejections += 1;
                    }
                    if let Some(c) = cache {
                        c.evict_vc(cache_key);
                    }
                }
                CachedProofArtifact::LeanExternal { .. } => {
                    if let Some(st) = stats.as_deref_mut() {
                        st.vc_replay_rejections += 1;
                    }
                    if let Some(c) = cache {
                        c.evict_vc(cache_key);
                    }
                }
            }
        } else {
            match artifact {
                CachedProofArtifact::AletheProof {
                    proof_text,
                    expected_asserts_fp: cached_asserts_fp,
                    ..
                } => {
                    let t_replay = std::time::Instant::now();
                    if cached_asserts_fp == live_expected_asserts_fp
                        && let Ok(report) = verify_alethe_proof_checked(
                            &proof_text,
                            &expected_asserts,
                            &vc.declarations,
                            effective_logic,
                            Some(&negated_goal),
                            vc.allow_vacuous,
                        )
                    {
                        let cert_bytes = alethe_certificate_byte_len(&proof_text);
                        let replay_ms = t_replay.elapsed().as_millis() as u64;
                        record_alethe_cert_metric(cert_bytes, replay_ms);
                        if let Some(st) = stats.as_deref_mut() {
                            st.vc_replayed_alethe += 1;
                        }
                        return (
                            VcResult {
                                name: vc.name.clone(),
                                vacuity,
                                conclusion: SatStatus::Unsat,
                                counterexample: None,
                                alethe_report: Some(report),
                                alethe_certificate_bytes: cert_bytes,
                                alethe_replay_ms: replay_ms,
                                error: None,
                            },
                            ProofOrigin::Replayed,
                        );
                    }
                    if let Some(st) = stats.as_deref_mut() {
                        st.vc_replay_rejections += 1;
                    }
                    if let Some(c) = cache {
                        c.evict_vc(cache_key);
                    }
                }
                CachedProofArtifact::SmtTrusted {
                    solver: cached_solver,
                    solver_version: cached_ver,
                    vacuity: cached_vac,
                } => {
                    let entry_trusted = cache_in_memory_trusted && in_memory_trusted;
                    if entry_trusted
                        && cached_solver == solver
                        && cached_ver == solver_ver
                        && cached_vac == VacuityStatus::Satisfiable
                        && (vc.allow_vacuous || cached_vac == vacuity)
                    {
                        if let Some(st) = stats.as_deref_mut() {
                            st.vc_replayed_smt_trusted += 1;
                        }
                        return (
                            VcResult {
                                name: vc.name.clone(),
                                vacuity,
                                conclusion: SatStatus::Unsat,
                                counterexample: None,
                                alethe_report: None,
                                alethe_certificate_bytes: 0,
                                alethe_replay_ms: 0,
                                error: None,
                            },
                            ProofOrigin::Replayed,
                        );
                    }
                    if !entry_trusted {
                        if let Some(st) = stats.as_deref_mut() {
                            st.vc_replay_rejections += 1;
                        }
                        if let Some(c) = cache {
                            c.evict_vc(cache_key);
                        }
                    }
                }
                CachedProofArtifact::LeanExternal { .. } => {
                    if let Some(st) = stats.as_deref_mut() {
                        st.vc_replay_rejections += 1;
                    }
                    if let Some(c) = cache {
                        c.evict_vc(cache_key);
                    }
                }
            }
        }
    }

    // Step 3: Fresh SMT solve (`UNSAT(H ∧ ¬C)`).
    if let Some(st) = stats {
        st.vc_fresh_solves += 1;
    }

    let mut captured_alethe: Option<(String, bool)> = None;
    let res = if strict {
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
                        let t_replay = std::time::Instant::now();
                        match verify_alethe_proof_checked(
                            &out,
                            &expected_asserts,
                            &vc.declarations,
                            effective_logic,
                            Some(&negated_goal),
                            vc.allow_vacuous,
                        ) {
                            Ok(report) => {
                                let cert_bytes = alethe_certificate_byte_len(&out);
                                let replay_ms = t_replay.elapsed().as_millis() as u64;
                                record_alethe_cert_metric(cert_bytes, replay_ms);
                                captured_alethe = Some((out, false));
                                VcResult {
                                    name: vc.name.clone(),
                                    vacuity,
                                    conclusion: SatStatus::Unsat,
                                    counterexample: None,
                                    alethe_report: Some(report),
                                    alethe_certificate_bytes: cert_bytes,
                                    alethe_replay_ms: replay_ms,
                                    error: None,
                                }
                            }
                            Err(e) => {
                                // Retry with `--no-arith-rewrite-equalities` (if `:rule hole` appeared)
                                // and/or `--dag-thresh=0` (if cvc5's default DAG sharing leaked a `:named`
                                // `@p_N` alias out of an `(anchor ...)` subproof), then STILL enforce
                                // full independent strict Alethe verification!
                                let mut retry_args: Vec<&str> =
                                    vec!["--produce-proofs", "--proof-format-mode=alethe"];
                                let has_anchor = out.contains("(anchor ");
                                let has_hole = e.message.contains(":rule hole");
                                if has_hole {
                                    retry_args.push("--no-arith-rewrite-equalities");
                                }
                                if has_anchor {
                                    retry_args.push("--dag-thresh=0");
                                }
                                let mut retry_ok = None;
                                if (has_hole || has_anchor)
                                    && let Ok(out2) =
                                        run_solver_raw(SmtSolver::Cvc5, &script, &retry_args)
                                    && parse_sat_line(&out2) == SatStatus::Unsat
                                {
                                    let t_replay2 = std::time::Instant::now();
                                    if let Ok(report2) = verify_alethe_proof_checked(
                                        &out2,
                                        &expected_asserts,
                                        &vc.declarations,
                                        effective_logic,
                                        Some(&negated_goal),
                                        vc.allow_vacuous,
                                    ) {
                                        let cert_bytes = alethe_certificate_byte_len(&out2);
                                        let replay_ms = t_replay2.elapsed().as_millis() as u64;
                                        record_alethe_cert_metric(cert_bytes, replay_ms);
                                        retry_ok = Some((out2, report2, cert_bytes, replay_ms));
                                    }
                                }
                                if let Some((out2, report2, cert_bytes, replay_ms)) = retry_ok {
                                    captured_alethe = Some((out2, has_hole));
                                    VcResult {
                                        name: vc.name.clone(),
                                        vacuity,
                                        conclusion: SatStatus::Unsat,
                                        counterexample: None,
                                        alethe_report: Some(report2),
                                        alethe_certificate_bytes: cert_bytes,
                                        alethe_replay_ms: replay_ms,
                                        error: None,
                                    }
                                } else {
                                    VcResult {
                                        name: vc.name.clone(),
                                        vacuity,
                                        conclusion: SatStatus::Unsat,
                                        counterexample: None,
                                        alethe_report: None,
                                        alethe_certificate_bytes: 0,
                                        alethe_replay_ms: 0,
                                        error: Some(format!(
                                            "--strict Alethe proof check failed for `{}`: {}",
                                            vc.name, e.message
                                        )),
                                    }
                                }
                            }
                        }
                    }
                    SatStatus::Sat => {
                        let ce_script = vc.render_refutation_script(false, true);
                        match run_solver_raw(SmtSolver::Cvc5, &ce_script, &["--produce-models"]) {
                            Ok(ce_out) if parse_sat_line(&ce_out) == SatStatus::Sat => VcResult {
                                name: vc.name.clone(),
                                vacuity,
                                conclusion: SatStatus::Sat,
                                counterexample: Some(ce_out),
                                alethe_report: None,
                                alethe_certificate_bytes: 0,
                                alethe_replay_ms: 0,
                                error: None,
                            },
                            Ok(ce_out) => {
                                let st = parse_sat_line(&ce_out);
                                let msg = if st == SatStatus::Unknown {
                                    format!(
                                        "cvc5 returned unknown while fetching counterexample model for `{}`",
                                        vc.name
                                    )
                                } else {
                                    format!(
                                        "counterexample model fetch for `{}` did not return sat: {}",
                                        vc.name,
                                        ce_out.lines().next().unwrap_or("<empty>").trim()
                                    )
                                };
                                VcResult {
                                    name: vc.name.clone(),
                                    vacuity,
                                    conclusion: SatStatus::Sat,
                                    counterexample: None,
                                    alethe_report: None,
                                    alethe_certificate_bytes: 0,
                                    alethe_replay_ms: 0,
                                    error: Some(msg),
                                }
                            }
                            Err(e) => VcResult {
                                name: vc.name.clone(),
                                vacuity,
                                conclusion: SatStatus::Sat,
                                counterexample: None,
                                alethe_report: None,
                                alethe_certificate_bytes: 0,
                                alethe_replay_ms: 0,
                                error: Some(format!(
                                    "counterexample model fetch failed for `{}`: {e}",
                                    vc.name
                                )),
                            },
                        }
                    }
                    SatStatus::Unknown => VcResult {
                        name: vc.name.clone(),
                        vacuity,
                        conclusion: SatStatus::Unknown,
                        counterexample: None,
                        alethe_report: None,
                        alethe_certificate_bytes: 0,
                        alethe_replay_ms: 0,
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
                alethe_certificate_bytes: 0,
                alethe_replay_ms: 0,
                error: Some(e),
            },
        }
    } else {
        let script = vc.render_refutation_script(false, false);
        match run_solver_raw(solver, &script, &[]) {
            Ok(out) => {
                let status = parse_sat_line(&out);
                if status == SatStatus::Sat {
                    let extra = match solver {
                        SmtSolver::Z3 => &[][..],
                        SmtSolver::Cvc5 => &["--produce-models"][..],
                    };
                    match run_solver_raw(solver, &vc.render_refutation_script(false, true), extra) {
                        Ok(ce_out) if parse_sat_line(&ce_out) == SatStatus::Sat => VcResult {
                            name: vc.name.clone(),
                            vacuity,
                            conclusion: SatStatus::Sat,
                            counterexample: Some(ce_out),
                            alethe_report: None,
                            alethe_certificate_bytes: 0,
                            alethe_replay_ms: 0,
                            error: None,
                        },
                        Ok(ce_out) => {
                            let st = parse_sat_line(&ce_out);
                            let msg = if st == SatStatus::Unknown {
                                format!(
                                    "{} returned unknown while fetching counterexample model for `{}`",
                                    solver.name(),
                                    vc.name
                                )
                            } else {
                                format!(
                                    "counterexample model fetch for `{}` did not return sat: {}",
                                    vc.name,
                                    ce_out.lines().next().unwrap_or("<empty>").trim()
                                )
                            };
                            VcResult {
                                name: vc.name.clone(),
                                vacuity,
                                conclusion: SatStatus::Sat,
                                counterexample: None,
                                alethe_report: None,
                                alethe_certificate_bytes: 0,
                                alethe_replay_ms: 0,
                                error: Some(msg),
                            }
                        }
                        Err(e) => VcResult {
                            name: vc.name.clone(),
                            vacuity,
                            conclusion: SatStatus::Sat,
                            counterexample: None,
                            alethe_report: None,
                            alethe_certificate_bytes: 0,
                            alethe_replay_ms: 0,
                            error: Some(format!(
                                "counterexample model fetch failed for `{}`: {e}",
                                vc.name
                            )),
                        },
                    }
                } else {
                    VcResult {
                        name: vc.name.clone(),
                        vacuity,
                        conclusion: status,
                        counterexample: None,
                        alethe_report: None,
                        alethe_certificate_bytes: 0,
                        alethe_replay_ms: 0,
                        error: None,
                    }
                }
            }
            Err(e) => VcResult {
                name: vc.name.clone(),
                vacuity,
                conclusion: SatStatus::Unknown,
                counterexample: None,
                alethe_report: None,
                alethe_certificate_bytes: 0,
                alethe_replay_ms: 0,
                error: Some(e),
            },
        }
    };

    // Store ONLY verified passing proofs with confirmed SAT(H) (never Unknown, Vacuous, failed, or error)!
    if let Some(c) = cache
        && res.vacuity == VacuityStatus::Satisfiable
        && res.is_proved(strict)
        && res.error.is_none()
    {
        if strict {
            if let Some((proof_text, retried_no_arith_rewrite)) = captured_alethe {
                c.put_vc(
                    cache_key,
                    CachedProofArtifact::AletheProof {
                        proof_text,
                        expected_asserts_fp: live_expected_asserts_fp,
                        retried_no_arith_rewrite,
                    },
                );
            }
        } else {
            c.put_vc(
                cache_key,
                CachedProofArtifact::SmtTrusted {
                    solver,
                    solver_version: solver_ver.to_owned(),
                    vacuity: res.vacuity,
                },
            );
        }
    }

    (res, ProofOrigin::Fresh)
}

/// Exact ZIL integer division (truncation toward zero, matching `zil-interp/src/arith.rs`).
/// Matches `-3 / 2 == -1`, `3 / -2 == -1`, `-3 / -2 == 1` (unlike SMT Euclidean `div`).
///
/// Simplifies ground constants, `r == ±1`, constant divisors (staying in `QF_LIA`), and
/// self-division `l == r` (`(ite (= l 0) 0 1)`, exact whenever `l != 0` and avoiding `QF_NIA`
/// Skolem crashes under `cvc5 --strict` Alethe!).
pub fn smt_trunc_div(l: &str, r: &str) -> String {
    let lc = crate::numeric_ops::parse_smt_int_const(l);
    let rc = crate::numeric_ops::parse_smt_int_const(r);
    if let (Some(lv), Some(rv)) = (lc, rc)
        && rv != 0
        && let Some(q) = lv.checked_div(rv)
    {
        return crate::numeric_ops::format_smt_signed(q);
    }
    if let Some(rv) = rc {
        if rv == 1 {
            return l.to_owned();
        }
        if rv == -1 {
            return format!("(- {l})");
        }
        if rv > 0 {
            return format!("(ite (>= {l} 0) (div {l} {rv}) (- (div (- {l}) {rv})))");
        }
        if rv < 0 {
            let d = rv.unsigned_abs();
            return format!("(ite (>= {l} 0) (- (div {l} {d})) (div (- {l}) {d}))");
        }
    }
    if l == r {
        return "1".to_owned();
    }
    format!(
        "(ite (>= {l} 0) (ite (> {r} 0) (div {l} {r}) (- (div {l} (- {r})))) (ite (> {r} 0) (- (div (- {l}) {r})) (div (- {l}) (- {r}))))"
    )
}

/// Exact ZIL integer remainder of the truncated quotient (`a - b * trunc_div(a, b)`).
/// Matches `-3 % 2 == -1`, `3 % -2 == 1`, `-3 % -2 == -1`, `i32::MIN % -1 == 0`, `i64::MIN % -1 == 0`.
pub fn smt_trunc_rem(l: &str, r: &str) -> String {
    let lc = crate::numeric_ops::parse_smt_int_const(l);
    let rc = crate::numeric_ops::parse_smt_int_const(r);
    if let (Some(lv), Some(rv)) = (lc, rc)
        && rv != 0
        && let Some(rem) = lv.checked_rem(rv)
    {
        return crate::numeric_ops::format_smt_signed(rem);
    }
    if matches!(rc, Some(1 | -1)) || l == r {
        return "0".to_owned();
    }
    let q = smt_trunc_div(l, r);
    format!("(- {l} (* {r} {q}))")
}

/// Exact ZIL wrapping arithmetic modulo `2^N` parameterized by target `pointer_width`.
pub fn smt_wrap_int_for_width(expr: &str, ty: zil_ir::body::IntTy, pointer_width: u32) -> String {
    let pw = normalize_pointer_width(pointer_width);
    let bits = ty.bits(pw);
    let modulus = 1u128 << bits;
    if ty.signed() {
        let half = 1u128 << (bits - 1);
        format!("(- (mod (+ {expr} {half}) {modulus}) {half})")
    } else {
        format!("(mod {expr} {modulus})")
    }
}

/// Exact ZIL wrapping arithmetic modulo `2^N` (matching `zil-interp/src/arith.rs` `wrap`) on 64-bit targets.
pub fn smt_wrap_int(expr: &str, ty: zil_ir::body::IntTy) -> String {
    smt_wrap_int_for_width(expr, ty, 64)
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
