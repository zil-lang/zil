//! Machine-audited, fail-closed `TrustLedger` and mandatory 8-metric scorecard.
//!
//! Core soundness invariant:
//! - NEVER treat "zero failures recorded" as "proved".
//! - Every proof obligation MUST be explicitly registered with an exhaustive
//!   [`ObligationStatus`]. Any `Failed`, `Unknown`, `Truncated`, `Unsupported`,
//!   or `Unproved` obligation (including unverified user `unsafe`/FFI blocks)
//!   prevents a `Proved` verdict.
//! - In `--strict` mode, `ProvedSmtTrusted` (unchecked solver verdict) and
//!   `BoundedOnly` are ALSO rejected; only independently verified proofs
//!   (`ProvedKernel`, `ProvedAlethe`, `ProvedLeanExternal`) satisfy `--strict`.

use crate::reuse::{ProofOrigin, ProofReuseStats};
use std::collections::BTreeSet;
use zil_base::json_string;

/// Verification policy controlling engine selection and trust requirements (v3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProofPolicy {
    /// Automatic dispatch: cheap structural/kernel checks, then SMT, then Lean when available.
    Auto,
    /// L2 bounded symbolic execution for rapid bug finding (never claims unbounded proof).
    Bounded,
    /// L3 unbounded SMT verification.
    Smt,
    /// L4 external Lean 4 verification.
    Lean,
    /// Strict hybrid: every obligation must be independently checked (`ProvedKernel`, `ProvedAlethe`, or `ProvedLeanExternal`).
    StrictHybrid,
    /// Strict Lean: every obligation must be discharged by external Lean 4 (`ProvedLeanExternal`).
    StrictLean,
}

impl ProofPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Bounded => "bounded",
            Self::Smt => "smt",
            Self::Lean => "lean",
            Self::StrictHybrid => "strict-hybrid",
            Self::StrictLean => "strict-lean",
        }
    }

    pub const fn verification_level(self) -> VerificationLevel {
        match self {
            Self::Bounded => VerificationLevel::Bounded,
            Self::Auto | Self::Smt | Self::StrictHybrid => VerificationLevel::Smt,
            Self::Lean | Self::StrictLean => VerificationLevel::Lean,
        }
    }

    pub const fn is_strict(self) -> bool {
        matches!(self, Self::StrictHybrid | Self::StrictLean)
    }

    pub const fn from_level_and_strict(level: VerificationLevel, strict: bool) -> Self {
        match (level, strict) {
            (VerificationLevel::Bounded, _) => Self::Bounded,
            (VerificationLevel::Lean, true) => Self::StrictLean,
            (VerificationLevel::Lean, false) => Self::Lean,
            (_, true) => Self::StrictHybrid,
            (_, false) => Self::Smt,
        }
    }
}

/// Four progressive verification levels (L1..L4) plus explicit L5 backend boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum VerificationLevel {
    /// L1: executable contracts / runtime checks.
    Runtime,
    /// L2: bounded symbolic checking over real Body IR (counterexample finding, 0 loop invariants).
    Bounded,
    /// L3: unbounded inductive SMT verification (optional `--strict` semantic Alethe proof checking).
    Smt,
    /// L4: external Lean 4 proof export & real Lean 4 execution + 4-Check Comparator.
    Lean,
}

impl VerificationLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            VerificationLevel::Runtime => "L1-runtime",
            VerificationLevel::Bounded => "L2-bounded",
            VerificationLevel::Smt => "L3-smt",
            VerificationLevel::Lean => "L4-lean",
        }
    }
}

/// Exhaustive per-obligation verification outcome (fail-closed).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ObligationStatus {
    /// Discharged by ZIL's internal K1–K8 minimal proof kernel.
    ProvedKernel,
    /// Discharged by SMT and independently verified step-by-step by our semantic Alethe checker.
    ProvedAlethe,
    /// Discharged by external SMT solver (UNSAT + SAT(H)) WITHOUT independent proof-object checking.
    ProvedSmtTrusted,
    /// Discharged by actually executing the external `lean` binary and passing all 4 Comparator checks.
    ProvedLeanExternal,
    /// Checked up to a finite path/depth bound only (NOT an unbounded proof).
    BoundedOnly,
    /// Declared `#axiom` or external FFI assumption (disclosed, never counted as proved).
    TrustedAxiom,
    /// Path or depth bound truncated exploration before covering all paths (blocks full proof).
    Truncated,
    /// Solver returned `unknown` or timed out (blocks full proof).
    Unknown,
    /// Spec clause or construct is not yet supported by the verifier (NEVER silently skipped!).
    Unsupported,
    /// Required obligation (e.g. `unsafe`/FFI block without contract) has no proof.
    Unproved,
    /// Refuted by counterexample, kernel violation, or strict proof-check failure.
    Failed,
}

impl ObligationStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ProvedKernel => "ProvedKernel",
            Self::ProvedAlethe => "ProvedAlethe",
            Self::ProvedSmtTrusted => "ProvedSmtTrusted",
            Self::ProvedLeanExternal => "ProvedLeanExternal",
            Self::BoundedOnly => "BoundedOnly",
            Self::TrustedAxiom => "TrustedAxiom",
            Self::Truncated => "Truncated",
            Self::Unknown => "Unknown",
            Self::Unsupported => "Unsupported",
            Self::Unproved => "Unproved",
            Self::Failed => "Failed",
        }
    }

    pub const fn satisfies_strict(self) -> bool {
        matches!(
            self,
            Self::ProvedKernel | Self::ProvedAlethe | Self::ProvedLeanExternal
        )
    }

    pub const fn satisfies_unbounded(self, strict: bool) -> bool {
        if strict {
            self.satisfies_strict()
        } else {
            matches!(
                self,
                Self::ProvedKernel
                    | Self::ProvedAlethe
                    | Self::ProvedSmtTrusted
                    | Self::ProvedLeanExternal
            )
        }
    }

    pub const fn is_unproved_or_incomplete(self) -> bool {
        matches!(
            self,
            Self::Truncated | Self::Unknown | Self::Unsupported | Self::Unproved | Self::Failed
        )
    }
}

/// Overall module verification verdict (never conflates `Incomplete`, `NoGoals`,
/// `ProvedWithAssumptions`, or `BoundedPass` with `Proved`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProveVerdict {
    /// Every registered obligation (at least one) is completely discharged at the requested
    /// level & policy, with zero truncations, zero unknowns, zero unsupported clauses,
    /// zero unverified unsafe blocks, and zero unclosed assumptions/axioms.
    Proved,
    /// Every registered obligation is discharged, but the proof closure relies on one or more
    /// `#axiom`, `TrustedAxiom`, `ffi_assumption`, or unclosed `stability_assumption` entries.
    ProvedWithAssumptions,
    /// Zero obligations were selected or registered for verification (never conflated with `Proved`).
    NoGoals,
    /// L2 bounded run found zero refutations within its bound (explicitly NOT an unbounded proof).
    BoundedPass,
    /// No direct counterexample, but one or more obligations were truncated, unknown, unsupported,
    /// unproved (e.g. unannotated `unsafe`/FFI), or relied on unchecked SMT in strict policy.
    Incomplete,
    /// At least one obligation was genuinely refuted by a counterexample, kernel violation,
    /// contract violation, or vacuous premise.
    Refuted,
    /// A bounded or over-approximated candidate counterexample was found (not yet confirmed concrete).
    CandidateCounterexample,
    /// Specification syntax, binding, typing, domain-of-definition, or bare-`requires` error.
    SpecError,
    /// Verification was cancelled via `CancellationToken` before completing.
    Cancelled,
    /// Cached/reused verification result is stale relative to current source inputs.
    Stale,
    /// At least one obligation failed (refutation, spec error, proof-check rejection, or solver error).
    Failed,
}

impl ProveVerdict {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Proved => "Proved",
            Self::ProvedWithAssumptions => "ProvedWithAssumptions",
            Self::NoGoals => "NoGoals",
            Self::BoundedPass => "BoundedPass",
            Self::Incomplete => "Incomplete",
            Self::Refuted => "Refuted",
            Self::CandidateCounterexample => "CandidateCounterexample",
            Self::SpecError => "SpecError",
            Self::Cancelled => "Cancelled",
            Self::Stale => "Stale",
            Self::Failed => "Failed",
        }
    }

    pub const fn is_failure(self) -> bool {
        matches!(
            self,
            Self::Failed | Self::Refuted | Self::CandidateCounterexample | Self::SpecError
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObligationEntry {
    pub name: String,
    pub phase: String,
    pub status: ObligationStatus,
    pub detail: String,
    pub counterexample: Option<String>,
    /// Explicit assumptions (`#axiom`, `ffi_assumption`, `stability_assumption`, etc.) relied on by this obligation.
    pub used_assumptions: BTreeSet<String>,
    /// Owning `#spec` block identifier when originating from a `#spec` declaration.
    pub block_id: Option<usize>,
    /// Explicitly `true` when the function has NO reachable normal `Return` path so its
    /// postcondition holds only vacuously on normal exits (Item 07 disclosure).
    pub vacuous_normal_exit: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AxiomEntry {
    pub name: String,
    pub reason: String,
    pub module: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProofRecord {
    pub obligation: String,
    pub engine: String,
    pub steps: usize,
    pub vacuity_checked: bool,
    pub proof_object_checked: bool,
    pub origin: ProofOrigin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnsafeObligationRecord {
    pub function: String,
    pub kind: String,
    pub proved: bool,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StabilityAssumption {
    pub function: String,
    pub scope: String,
    pub source: String,
}

/// Machine-readable classification of why a formal obligation failed.
///
/// Negative verification tests and external regression harnesses MUST inspect
/// `FailureKind` so tool/infrastructure errors (`SolverError`, `ToolUnavailable`,
/// `TruncatedOrUnknown`, `SpecOrInputError`, `ProofCheckRejected`) and over-approximated
/// models (`CandidateCounterexample`) can NEVER impersonate genuine semantic/property
/// refutations (`Counterexample`, `KernelViolation`, `ContractViolation`, `VacuousPremise`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FailureKind {
    /// Refuted by a concrete solver counterexample (`sat` model) on a non-over-approximated VC.
    Counterexample,
    /// SAT model found on an over-approximated/havoced or bounded VC (NOT a confirmed concrete refutation).
    CandidateCounterexample,
    /// Rejected by the internal K1-K8 proof kernel.
    KernelViolation,
    /// Rejected by static/structural contract, ownership, ghost-linear, protocol,
    /// or stability rules.
    ContractViolation,
    /// Premise anti-vacuity check proved hypotheses unsatisfiable (`UNSAT(H)`).
    VacuousPremise,
    /// Independent proof-object checker (`--strict` Alethe or Lean 4 Comparator)
    /// rejected the proof object (fail-closed -> `Incomplete`, NEVER `Refuted`).
    ProofCheckRejected,
    /// External SMT/Lean tool crashed, exited non-zero, timed out, or returned an
    /// SMT-LIB protocol error — NEVER a valid property counterexample.
    SolverError,
    /// Required external verification tool was unavailable.
    ToolUnavailable,
    /// Exploration truncated or solver returned `unknown` without refutation.
    TruncatedOrUnknown,
    /// Malformed/unsupported formal specification, target mismatch, or invalid input.
    SpecOrInputError,
}

impl FailureKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Counterexample => "counterexample",
            Self::CandidateCounterexample => "candidate_counterexample",
            Self::KernelViolation => "kernel_violation",
            Self::ContractViolation => "contract_violation",
            Self::VacuousPremise => "vacuous_premise",
            Self::ProofCheckRejected => "proof_check_rejected",
            Self::SolverError => "solver_error",
            Self::ToolUnavailable => "tool_unavailable",
            Self::TruncatedOrUnknown => "truncated_or_unknown",
            Self::SpecOrInputError => "spec_or_input_error",
        }
    }

    pub const fn is_tool_or_infra_failure(self) -> bool {
        matches!(self, Self::SolverError | Self::ToolUnavailable)
    }

    /// True ONLY for genuine semantic/property refutations (NEVER `ProofCheckRejected`,
    /// `CandidateCounterexample`, `SolverError`, `ToolUnavailable`, or `TruncatedOrUnknown`).
    pub const fn is_genuine_property_rejection(self) -> bool {
        matches!(
            self,
            Self::Counterexample
                | Self::KernelViolation
                | Self::ContractViolation
                | Self::VacuousPremise
        )
    }

    /// True when the failure represents an incomplete/unverified result rather than a refutation.
    pub const fn is_incomplete_failure(self) -> bool {
        matches!(
            self,
            Self::ProofCheckRejected
                | Self::SolverError
                | Self::ToolUnavailable
                | Self::TruncatedOrUnknown
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailureRecord {
    pub obligation: String,
    pub owner: Option<String>,
    pub clause: Option<String>,
    pub path_id: Option<String>,
    pub phase: String,
    pub kind: FailureKind,
    pub reason: String,
    pub counterexample: Option<String>,
}

/// Complete, auditable, fail-closed trust boundary ledger emitted with every `ProvedModule`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrustLedger {
    /// Complete registry of EVERY obligation generated during verification (fail-closed).
    pub obligations: Vec<ObligationEntry>,
    /// Every `#axiom` or external FFI assumption active in the proof closure (never hidden).
    pub axioms: Vec<AxiomEntry>,
    /// Explicit environment `stable <path>` assumptions relied on across suspension points.
    pub stability_assumptions: Vec<StabilityAssumption>,
    /// Lemmas/laws checked directly by the internal K1–K8 proof kernel.
    pub kernel_checked_lemmas: Vec<ProofRecord>,
    /// VCs discharged by SMT with step-by-step semantically verified Alethe proof objects (`--strict`).
    pub smt_checked_proofs: Vec<ProofRecord>,
    /// VCs discharged by SMT solver verdict without full semantic proof-object verification.
    pub smt_trusted_vcs: Vec<ProofRecord>,
    /// Bounded symbolic checks executed at L2.
    pub bounded_checks: Vec<ProofRecord>,
    /// External Lean 4 theorems verified by real `lean` execution + all 4 Comparator checks.
    pub lean_checked_theorems: Vec<ProofRecord>,
    /// Sequential `unsafe` / FFI / `Drop` / `ghost linear` proof obligations.
    pub unsafe_obligations: Vec<UnsafeObligationRecord>,
    /// Explicit L5 backend trust disclosure (honest boundary vs. CompCert/CakeML).
    pub compiler_backend_trust: String,
    /// Unproved obligations or counterexamples found.
    pub failures: Vec<FailureRecord>,
    /// Proof reuse counters (fresh solves, replayed Alethe/SMT/Lean evidence, rejections, revocations).
    pub reuse_stats: ProofReuseStats,
    /// Per-obligation `(certificate_bytes, replay_ms)` measurements for checked proof certificates
    /// (excluded from `semantic_eq` since wall-clock replay time varies across runs).
    pub proof_cert_metrics: std::collections::BTreeMap<String, (usize, u64)>,
    /// Set to `true` when verification was cancelled via `CancellationToken`.
    pub cancelled: bool,
    /// Set to `true` when the ledger represents a stale snapshot.
    pub stale: bool,
}

/// Honest proof scorecard separating real generated text lines, proof step counts,
/// and runtime-unmeasured static audit fields.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProveMetrics {
    /// 1. Ordinary program lines of code (non-blank `.zil` runtime source ONLY; never subtracts `.zilp`).
    pub program_loc: usize,
    /// 2. Independent business specification lines of code (`#spec`, `#inv`, `#model`, `#protocol`).
    pub spec_loc: usize,
    /// 3. Manual proof lines of code (`#lemma` proof bodies, `#proof`, `#invariant`).
    pub manual_proof_loc: usize,
    /// 4. Real non-empty lines of generated proof scripts (`generated_smt_lines + exported_lean_lines`).
    ///    Never includes constant per-VC estimates or Alethe proof step counts.
    pub auto_generated_proof_loc: usize,
    /// Number of verification conditions emitted during symbolic execution / protocol checks.
    pub generated_vc_count: usize,
    /// Non-empty lines of generated SMT-LIB2 scripts (measured directly from rendered VCs).
    pub generated_smt_lines: usize,
    /// Non-empty lines of exported Lean 4 theorem files (measured directly from exported files).
    pub exported_lean_lines: usize,
    /// Total independently checked semantic Alethe proof steps (kept strictly separate from LOC).
    pub alethe_proof_steps: usize,
    /// Total independently checked Alethe proof certificate size in bytes (Item 13).
    pub alethe_certificate_bytes: usize,
    /// Total wall-clock time in milliseconds spent replaying/verifying Alethe proof certificates (Item 13).
    pub alethe_replay_ms: u64,
    /// Total internal proof-kernel steps across checked lemmas/laws (kept strictly separate from LOC).
    pub kernel_proof_steps: usize,
    /// 5. Domain-specific verifier adapter LOC — `None` at runtime because verifier source
    ///    adapter audits are performed statically rather than hardcoded as a runtime `0`.
    pub verifier_adapter_loc: Option<usize>,
    /// 6. Unproved / incomplete / failed obligations count.
    pub unproved_obligations: usize,
    /// 7. Trusted axioms + external FFI assumptions count.
    pub trusted_axioms: usize,
    /// 8. Verification wall-clock time in milliseconds (`zil prove` only; normal `zil build` delta is 0).
    pub prove_ms: u64,
}

impl TrustLedger {
    /// Pre-registers a parsed formal obligation from `SpecIR` as `Unproved` so that
    /// no verifier pass can ever silently omit or ignore a user-written formal requirement.
    pub fn preregister_obligation(
        &mut self,
        name: impl Into<String>,
        phase: impl Into<String>,
        detail: impl Into<String>,
    ) {
        self.preregister_obligation_with_block(name, phase, detail, None);
    }

    /// Pre-registers a parsed formal obligation with its owning `#spec` `block_id`.
    pub fn preregister_obligation_with_block(
        &mut self,
        name: impl Into<String>,
        phase: impl Into<String>,
        detail: impl Into<String>,
        block_id: Option<usize>,
    ) {
        let name = name.into();
        if self.obligations.iter().any(|o| o.name == name) {
            return;
        }
        self.obligations.push(ObligationEntry {
            name,
            phase: phase.into(),
            status: ObligationStatus::Unproved,
            detail: detail.into(),
            counterexample: None,
            used_assumptions: BTreeSet::new(),
            block_id,
            vacuous_normal_exit: false,
        });
    }

    /// Records or updates an obligation outcome. If an obligation with the same `name`
    /// was pre-registered (or recorded earlier), updates it in place without ever
    /// overwriting a `Failed` verdict with a passing status.
    pub fn record_obligation(
        &mut self,
        name: impl Into<String>,
        phase: impl Into<String>,
        status: ObligationStatus,
        detail: impl Into<String>,
        counterexample: Option<String>,
    ) {
        self.record_obligation_with_block(name, phase, status, detail, counterexample, None);
    }

    /// Records or updates an obligation outcome with optional `#spec` `block_id`.
    pub fn record_obligation_with_block(
        &mut self,
        name: impl Into<String>,
        phase: impl Into<String>,
        status: ObligationStatus,
        detail: impl Into<String>,
        counterexample: Option<String>,
        block_id: Option<usize>,
    ) {
        let name = name.into();
        let phase = phase.into();
        let detail = detail.into();
        if let Some(existing) = self.obligations.iter_mut().find(|o| o.name == name) {
            if existing.status == ObligationStatus::Failed && status != ObligationStatus::Failed {
                return;
            }
            existing.phase = phase;
            existing.status = status;
            existing.detail = detail;
            if counterexample.is_some() {
                existing.counterexample = counterexample;
            }
            if block_id.is_some() {
                existing.block_id = block_id;
            }
            return;
        }
        self.obligations.push(ObligationEntry {
            name,
            phase,
            status,
            detail,
            counterexample,
            used_assumptions: BTreeSet::new(),
            block_id,
            vacuous_normal_exit: false,
        });
    }

    /// Explicitly discloses that a postcondition obligation holds vacuously on normal exits
    /// because the function has NO reachable normal `Return` path (Item 07).
    pub fn mark_obligation_vacuous_normal_exit(&mut self, name: &str, detail: impl Into<String>) {
        if let Some(existing) = self.obligations.iter_mut().find(|o| o.name == name) {
            existing.vacuous_normal_exit = true;
            existing.detail = detail.into();
        }
    }

    /// Attaches an assumption identifier (e.g. `#axiom`, `ffi_assumption::...`,
    /// `stability_assumption::...`) to a registered obligation.
    pub fn mark_obligation_assumption(&mut self, name: &str, assumption: impl Into<String>) {
        if let Some(existing) = self.obligations.iter_mut().find(|o| o.name == name) {
            existing.used_assumptions.insert(assumption.into());
        }
    }

    /// Marks any pre-registered obligations matching `name` as resolved with `status`
    /// (ONLY transitioning obligations currently in `Unproved` state).
    pub fn resolve_preregistered(
        &mut self,
        name: &str,
        phase: &str,
        status: ObligationStatus,
        detail: impl Into<String>,
    ) {
        let detail = detail.into();
        if let Some(existing) = self.obligations.iter_mut().find(|o| o.name == name)
            && existing.status == ObligationStatus::Unproved
        {
            existing.phase = phase.to_owned();
            existing.status = status;
            existing.detail = detail;
        }
    }

    /// Returns `true` if any obligation or ledger entry relies on `#axiom`, `TrustedAxiom`,
    /// `ffi_assumption`, or an unclosed `stability_assumption`.
    pub fn has_assumptions(&self) -> bool {
        !self.axioms.is_empty()
            || !self.stability_assumptions.is_empty()
            || self.obligations.iter().any(|o| {
                o.status == ObligationStatus::TrustedAxiom
                    || !o.used_assumptions.is_empty()
                    || o.name.starts_with("ffi_assumption::")
            })
    }

    pub fn count_by_status(&self, status: ObligationStatus) -> usize {
        self.obligations
            .iter()
            .filter(|o| o.status == status)
            .count()
    }

    pub fn incomplete_or_failed_count(&self, strict: bool) -> usize {
        let mut n = self.failures.len();
        for o in &self.obligations {
            match o.status {
                ObligationStatus::Truncated
                | ObligationStatus::Unknown
                | ObligationStatus::Unsupported
                | ObligationStatus::Unproved => n += 1,
                ObligationStatus::ProvedSmtTrusted | ObligationStatus::BoundedOnly if strict => {
                    n += 1;
                }
                _ => {}
            }
        }
        // Also count any unproved unsafe obligation not already registered in `obligations`.
        let unproved_unsafe = self
            .unsafe_obligations
            .iter()
            .filter(|u| {
                !u.proved
                    && !self.obligations.iter().any(|o| {
                        o.name.contains(&u.function) && o.status.is_unproved_or_incomplete()
                    })
            })
            .count();
        n + unproved_unsafe
    }

    /// Computes the fail-closed overall verdict for the requested verification level and strictness.
    ///
    /// - Returns `Cancelled` / `Stale` if flagged.
    /// - Returns `Incomplete` (NEVER `Refuted`) when failures consist exclusively of proof-object
    ///   certificate rejections (`ProofCheckRejected`).
    /// - Returns `NoGoals` (NEVER `Proved`) when 0 obligations were registered/verified.
    /// - Returns `ProvedWithAssumptions` (NEVER `Proved`) when any `#axiom`, `TrustedAxiom`,
    ///   `ffi_assumption`, or unclosed `stability_assumption` is present.
    pub fn verdict(&self, level: VerificationLevel, strict: bool) -> ProveVerdict {
        if self.cancelled {
            return ProveVerdict::Cancelled;
        }
        if self.stale {
            return ProveVerdict::Stale;
        }
        if !self.failures.is_empty()
            || self
                .obligations
                .iter()
                .any(|o| o.status == ObligationStatus::Failed)
        {
            if !self.failures.is_empty()
                && self.failures.iter().all(|f| {
                    matches!(
                        f.kind,
                        FailureKind::ProofCheckRejected | FailureKind::TruncatedOrUnknown
                    )
                })
            {
                return ProveVerdict::Incomplete;
            }
            return ProveVerdict::Failed;
        }
        if self.unsafe_obligations.iter().any(|u| !u.proved) {
            return ProveVerdict::Incomplete;
        }
        for o in &self.obligations {
            match o.status {
                ObligationStatus::Truncated
                | ObligationStatus::Unknown
                | ObligationStatus::Unsupported
                | ObligationStatus::Unproved => return ProveVerdict::Incomplete,
                ObligationStatus::ProvedSmtTrusted if strict => return ProveVerdict::Incomplete,
                ObligationStatus::BoundedOnly if strict || level >= VerificationLevel::Smt => {
                    return ProveVerdict::Incomplete;
                }
                _ => {}
            }
        }
        if self.obligations.is_empty() && self.unsafe_obligations.is_empty() {
            return ProveVerdict::NoGoals;
        }
        if level == VerificationLevel::Bounded {
            return ProveVerdict::BoundedPass;
        }
        if self.has_assumptions() {
            return ProveVerdict::ProvedWithAssumptions;
        }
        ProveVerdict::Proved
    }

    /// Computes the fine-grained v3 verdict under a [`ProofPolicy`], distinguishing
    /// `SpecError`, `Refuted`, `CandidateCounterexample`, `Incomplete`, `Failed`, `NoGoals`,
    /// `ProvedWithAssumptions`, `StrictLean`, `Cancelled`, and `Stale`.
    ///
    /// Accuracy invariants:
    /// - `ProofCheckRejected`, `SolverError`, `ToolUnavailable`, `TruncatedOrUnknown` yield
    ///   `Incomplete` (NEVER `Refuted`!).
    /// - `CandidateCounterexample` (over-approximated/havoced SAT model) yields
    ///   `CandidateCounterexample` (NEVER `Refuted`!).
    /// - ONLY genuine non-over-approximated refutations (`Counterexample`, `KernelViolation`,
    ///   `ContractViolation`, `VacuousPremise`) yield `Refuted`.
    pub fn verdict_for_policy(&self, policy: ProofPolicy) -> ProveVerdict {
        if self.cancelled {
            return ProveVerdict::Cancelled;
        }
        if self.stale {
            return ProveVerdict::Stale;
        }
        if !self.failures.is_empty()
            || self
                .obligations
                .iter()
                .any(|o| o.status == ObligationStatus::Failed)
        {
            if self
                .failures
                .iter()
                .any(|f| f.kind == FailureKind::SpecOrInputError)
            {
                return ProveVerdict::SpecError;
            }
            if self
                .failures
                .iter()
                .any(|f| f.kind.is_genuine_property_rejection())
            {
                if policy == ProofPolicy::Bounded
                    && self.failures.iter().all(|f| {
                        matches!(
                            f.kind,
                            FailureKind::Counterexample | FailureKind::CandidateCounterexample
                        )
                    })
                    && self.failures.iter().any(|f| {
                        f.kind == FailureKind::CandidateCounterexample
                            || f.phase.contains("candidate")
                            || f.reason.contains("candidate")
                    })
                {
                    return ProveVerdict::CandidateCounterexample;
                }
                return ProveVerdict::Refuted;
            }
            if self
                .failures
                .iter()
                .any(|f| f.kind == FailureKind::CandidateCounterexample)
            {
                return ProveVerdict::CandidateCounterexample;
            }
            if !self.failures.is_empty()
                && self.failures.iter().all(|f| f.kind.is_incomplete_failure())
            {
                return ProveVerdict::Incomplete;
            }
            return ProveVerdict::Failed;
        }
        if self.unsafe_obligations.iter().any(|u| !u.proved) {
            return ProveVerdict::Incomplete;
        }
        let level = policy.verification_level();
        let strict = policy.is_strict();
        for o in &self.obligations {
            match o.status {
                ObligationStatus::Truncated
                | ObligationStatus::Unknown
                | ObligationStatus::Unsupported
                | ObligationStatus::Unproved => return ProveVerdict::Incomplete,
                ObligationStatus::ProvedSmtTrusted if strict => return ProveVerdict::Incomplete,
                ObligationStatus::BoundedOnly if strict || level >= VerificationLevel::Smt => {
                    return ProveVerdict::Incomplete;
                }
                ObligationStatus::ProvedKernel
                | ObligationStatus::ProvedAlethe
                | ObligationStatus::ProvedSmtTrusted
                    if policy == ProofPolicy::StrictLean =>
                {
                    return ProveVerdict::Incomplete;
                }
                _ => {}
            }
        }
        if self.obligations.is_empty() && self.unsafe_obligations.is_empty() {
            return ProveVerdict::NoGoals;
        }
        if policy == ProofPolicy::Bounded {
            return ProveVerdict::BoundedPass;
        }
        if self.has_assumptions() {
            return ProveVerdict::ProvedWithAssumptions;
        }
        ProveVerdict::Proved
    }

    /// Fail-closed check: returns `true` ONLY when `verdict == Proved` (zero failures,
    /// zero truncations, zero unknowns, zero unsupported clauses, zero unverified unsafe blocks,
    /// zero assumptions, at least one obligation, and in `--strict` mode zero unchecked SMT or
    /// bounded-only obligations).
    pub fn is_clean_for(&self, level: VerificationLevel, strict: bool) -> bool {
        self.verdict(level, strict) == ProveVerdict::Proved
    }

    /// Default fail-closed clean check for L3 non-strict unbounded verification.
    pub fn is_clean(&self) -> bool {
        self.is_clean_for(VerificationLevel::Smt, false)
    }

    /// True if any recorded failure was caused by an external tool/solver crash
    /// or unavailability rather than a genuine semantic property refutation.
    pub fn has_tool_or_infra_failure(&self) -> bool {
        self.failures
            .iter()
            .any(|f| f.kind.is_tool_or_infra_failure())
    }

    pub fn total_proved(&self) -> usize {
        self.kernel_checked_lemmas.len()
            + self.smt_checked_proofs.len()
            + self.smt_trusted_vcs.len()
            + self.bounded_checks.len()
            + self.lean_checked_theorems.len()
            + self.unsafe_obligations.iter().filter(|u| u.proved).count()
    }

    /// Semantic cold-vs-warm parity check: verifies identical obligations, axioms,
    /// stability assumptions, unsafe obligations, failures, backend trust disclosure, and
    /// proof records (ignoring only `ProofRecord.origin` and `reuse_stats`).
    pub fn semantic_eq(&self, other: &Self) -> bool {
        fn strip_origin(xs: &[ProofRecord]) -> Vec<(&str, &str, usize, bool, bool)> {
            xs.iter()
                .map(|r| {
                    (
                        r.obligation.as_str(),
                        r.engine.as_str(),
                        r.steps,
                        r.vacuity_checked,
                        r.proof_object_checked,
                    )
                })
                .collect()
        }
        self.obligations == other.obligations
            && self.axioms == other.axioms
            && self.stability_assumptions == other.stability_assumptions
            && strip_origin(&self.kernel_checked_lemmas)
                == strip_origin(&other.kernel_checked_lemmas)
            && strip_origin(&self.smt_checked_proofs) == strip_origin(&other.smt_checked_proofs)
            && strip_origin(&self.smt_trusted_vcs) == strip_origin(&other.smt_trusted_vcs)
            && strip_origin(&self.bounded_checks) == strip_origin(&other.bounded_checks)
            && strip_origin(&self.lean_checked_theorems)
                == strip_origin(&other.lean_checked_theorems)
            && self.unsafe_obligations == other.unsafe_obligations
            && self.compiler_backend_trust == other.compiler_backend_trust
            && self.failures == other.failures
            && self.cancelled == other.cancelled
            && self.stale == other.stale
    }

    pub fn to_json(
        &self,
        metrics: &ProveMetrics,
        level: VerificationLevel,
        strict: bool,
    ) -> String {
        self.to_json_with_telemetry(metrics, level, strict, None, None)
    }

    pub fn to_json_with_telemetry(
        &self,
        metrics: &ProveMetrics,
        level: VerificationLevel,
        strict: bool,
        verification_runs: Option<usize>,
        telemetry: Option<zil_base::telemetry::InvocationCounts>,
    ) -> String {
        let verdict = self.verdict(level, strict);
        let axioms_json: Vec<String> = self
            .axioms
            .iter()
            .map(|a| {
                format!(
                    "{{\"name\":{},\"reason\":{},\"module\":{}}}",
                    json_string(&a.name),
                    json_string(&a.reason),
                    json_string(&a.module)
                )
            })
            .collect();
        let stability_json: Vec<String> = self
            .stability_assumptions
            .iter()
            .map(|s| {
                format!(
                    "{{\"function\":{},\"scope\":{},\"source\":{}}}",
                    json_string(&s.function),
                    json_string(&s.scope),
                    json_string(&s.source)
                )
            })
            .collect();
        let obligations_json: Vec<String> = self
            .obligations
            .iter()
            .map(|o| {
                let ce = match &o.counterexample {
                    Some(c) => json_string(c),
                    None => "null".to_owned(),
                };
                let assumptions: Vec<String> =
                    o.used_assumptions.iter().map(|a| json_string(a)).collect();
                let bid = match o.block_id {
                    Some(b) => b.to_string(),
                    None => "null".to_owned(),
                };
                format!(
                    "{{\"name\":{},\"phase\":{},\"status\":{},\"detail\":{},\"counterexample\":{},\"used_assumptions\":[{}],\"block_id\":{},\"vacuous_normal_exit\":{}}}",
                    json_string(&o.name),
                    json_string(&o.phase),
                    json_string(o.status.as_str()),
                    json_string(&o.detail),
                    ce,
                    assumptions.join(","),
                    bid,
                    o.vacuous_normal_exit
                )
            })
            .collect();
        let failures_json: Vec<String> = self
            .failures
            .iter()
            .map(|f| {
                let owner = match &f.owner {
                    Some(v) => json_string(v),
                    None => "null".to_owned(),
                };
                let clause = match &f.clause {
                    Some(v) => json_string(v),
                    None => "null".to_owned(),
                };
                let path_id = match &f.path_id {
                    Some(v) => json_string(v),
                    None => "null".to_owned(),
                };
                let ce = match &f.counterexample {
                    Some(c) => json_string(c),
                    None => "null".to_owned(),
                };
                format!(
                    "{{\"obligation\":{},\"owner\":{},\"clause\":{},\"path_id\":{},\"phase\":{},\"kind\":{},\"reason\":{},\"counterexample\":{}}}",
                    json_string(&f.obligation),
                    owner,
                    clause,
                    path_id,
                    json_string(&f.phase),
                    json_string(f.kind.as_str()),
                    json_string(&f.reason),
                    ce
                )
            })
            .collect();
        let all_records = self
            .kernel_checked_lemmas
            .iter()
            .chain(self.smt_checked_proofs.iter())
            .chain(self.smt_trusted_vcs.iter())
            .chain(self.bounded_checks.iter())
            .chain(self.lean_checked_theorems.iter());
        let mut fresh_records = 0usize;
        let mut replayed_records = 0usize;
        let mut uncovered_records = 0usize;
        let mut proof_records_json: Vec<String> = Vec::new();
        for rec in all_records {
            match rec.origin {
                ProofOrigin::Fresh => fresh_records += 1,
                ProofOrigin::Replayed => replayed_records += 1,
                ProofOrigin::Uncovered => uncovered_records += 1,
            }
            let (cert_bytes, replay_ms) = self
                .proof_cert_metrics
                .get(&rec.obligation)
                .copied()
                .unwrap_or((0, 0));
            proof_records_json.push(format!(
                "{{\"obligation\":{},\"engine\":{},\"steps\":{},\"vacuity_checked\":{},\"proof_object_checked\":{},\"origin\":{},\"certificate_bytes\":{},\"replay_ms\":{}}}",
                json_string(&rec.obligation),
                json_string(&rec.engine),
                rec.steps,
                rec.vacuity_checked,
                rec.proof_object_checked,
                json_string(rec.origin.as_str()),
                cert_bytes,
                replay_ms,
            ));
        }
        let adapter_loc_json = match metrics.verifier_adapter_loc {
            Some(n) => n.to_string(),
            None => "null".to_owned(),
        };
        let telemetry_prefix = match (verification_runs, telemetry) {
            (Some(vruns), Some(counts)) => format!(
                "\"verification_runs\":{},\"prover_calls\":{},\"external_solver_invocations\":{},",
                vruns, counts.prover_calls, counts.external_solver_invocations
            ),
            (None, Some(counts)) => format!(
                "\"prover_calls\":{},\"external_solver_invocations\":{},",
                counts.prover_calls, counts.external_solver_invocations
            ),
            (Some(vruns), None) => format!("\"verification_runs\":{},", vruns),
            (None, None) => String::new(),
        };
        format!(
            concat!(
                "{{\"status\":{},\"verdict\":{},\"level\":{},\"strict\":{},{}",
                "\"trust_ledger\":{{",
                "\"axioms\":[{}],",
                "\"stability_assumptions\":[{}],",
                "\"kernel_checked_lemmas\":{},",
                "\"smt_checked_proofs\":{},",
                "\"smt_trusted_vcs\":{},",
                "\"bounded_checks\":{},",
                "\"lean_checked_theorems\":{},",
                "\"unsafe_obligations_proved\":{},",
                "\"unsafe_obligations_total\":{},",
                "\"truncated_obligations\":{},",
                "\"unknown_obligations\":{},",
                "\"unsupported_obligations\":{},",
                "\"unproved_obligations\":{},",
                "\"compiler_backend_trust\":{},",
                "\"proof_records\":[{}],",
                "\"reuse\":{{",
                "\"fresh_proof_records\":{},",
                "\"replayed_proof_records\":{},",
                "\"uncovered_proof_records\":{},",
                "\"vc_fresh_solves\":{},",
                "\"vc_replayed_alethe\":{},",
                "\"vc_replayed_smt_trusted\":{},",
                "\"vc_uncovered\":{},",
                "\"vc_replay_rejections\":{},",
                "\"vc_strict_trust_rejections\":{},",
                "\"lean_fresh_runs\":{},",
                "\"lean_replayed_receipts\":{},",
                "\"lean_replay_rejections\":{},",
                "\"revoked_obligations\":{}",
                "}},",
                "\"obligations\":[{}],",
                "\"failures\":[{}]",
                "}},",
                "\"metrics\":{{",
                "\"program_loc\":{},",
                "\"spec_loc\":{},",
                "\"manual_proof_loc\":{},",
                "\"auto_generated_proof_loc\":{},",
                "\"generated_vc_count\":{},",
                "\"generated_smt_lines\":{},",
                "\"exported_lean_lines\":{},",
                "\"alethe_proof_steps\":{},",
                "\"alethe_certificate_bytes\":{},",
                "\"alethe_replay_ms\":{},",
                "\"kernel_proof_steps\":{},",
                "\"verifier_adapter_loc\":{},",
                "\"unproved_obligations\":{},",
                "\"trusted_axioms\":{},",
                "\"prove_ms\":{}",
                "}}}}"
            ),
            json_string(verdict.as_str()),
            json_string(verdict.as_str()),
            json_string(level.as_str()),
            strict,
            telemetry_prefix,
            axioms_json.join(","),
            stability_json.join(","),
            self.kernel_checked_lemmas.len(),
            self.smt_checked_proofs.len(),
            self.smt_trusted_vcs.len(),
            self.bounded_checks.len(),
            self.lean_checked_theorems.len(),
            self.unsafe_obligations.iter().filter(|u| u.proved).count(),
            self.unsafe_obligations.len(),
            self.count_by_status(ObligationStatus::Truncated),
            self.count_by_status(ObligationStatus::Unknown),
            self.count_by_status(ObligationStatus::Unsupported),
            self.count_by_status(ObligationStatus::Unproved),
            json_string(&self.compiler_backend_trust),
            proof_records_json.join(","),
            fresh_records,
            replayed_records,
            uncovered_records,
            self.reuse_stats.vc_fresh_solves,
            self.reuse_stats.vc_replayed_alethe,
            self.reuse_stats.vc_replayed_smt_trusted,
            self.reuse_stats.vc_uncovered,
            self.reuse_stats.vc_replay_rejections,
            self.reuse_stats.vc_strict_trust_rejections,
            self.reuse_stats.lean_fresh_runs,
            self.reuse_stats.lean_replayed_receipts,
            self.reuse_stats.lean_replay_rejections,
            self.reuse_stats.revoked_obligations,
            obligations_json.join(","),
            failures_json.join(","),
            metrics.program_loc,
            metrics.spec_loc,
            metrics.manual_proof_loc,
            metrics.auto_generated_proof_loc,
            metrics.generated_vc_count,
            metrics.generated_smt_lines,
            metrics.exported_lean_lines,
            metrics.alethe_proof_steps,
            metrics.alethe_certificate_bytes,
            metrics.alethe_replay_ms,
            metrics.kernel_proof_steps,
            adapter_loc_json,
            metrics.unproved_obligations,
            metrics.trusted_axioms,
            metrics.prove_ms
        )
    }
}
