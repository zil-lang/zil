//! Machine-audited, fail-closed `TrustLedger` and mandatory 8-metric scorecard.
//!
//! Core soundness invariant (P0-2):
//! - NEVER treat "zero failures recorded" as "proved".
//! - Every proof obligation MUST be explicitly registered with an exhaustive
//!   [`ObligationStatus`]. Any `Failed`, `Unknown`, `Truncated`, `Unsupported`,
//!   or `Unproved` obligation (including unverified user `unsafe`/FFI blocks)
//!   prevents a `Proved` verdict.
//! - In `--strict` mode, `ProvedSmtTrusted` (unchecked solver verdict) and
//!   `BoundedOnly` are ALSO rejected; only independently verified proofs
//!   (`ProvedKernel`, `ProvedAlethe`, `ProvedLeanExternal`) satisfy `--strict`.

use zil_base::json_string;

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

/// Overall module verification verdict (never conflates `Incomplete` or `BoundedPass` with `Proved`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProveVerdict {
    /// Every registered obligation is completely discharged at the requested level & strictness,
    /// with zero truncations, zero unknowns, zero unsupported clauses, and zero unverified unsafe blocks.
    Proved,
    /// L2 bounded run found zero refutations within its bound (explicitly NOT an unbounded proof).
    BoundedPass,
    /// No direct counterexample, but one or more obligations were truncated, unknown, unsupported,
    /// unproved (e.g. unannotated `unsafe`/FFI), or relied on unchecked SMT in `--strict` mode.
    Incomplete,
    /// At least one obligation was refuted or violated a kernel/fidelity invariant.
    Failed,
}

impl ProveVerdict {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Proved => "Proved",
            Self::BoundedPass => "BoundedPass",
            Self::Incomplete => "Incomplete",
            Self::Failed => "Failed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObligationEntry {
    pub name: String,
    pub phase: String,
    pub status: ObligationStatus,
    pub detail: String,
    pub counterexample: Option<String>,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailureRecord {
    pub obligation: String,
    pub phase: String,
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
}

/// The mandatory 8-metric scorecard (GPT-6 / V4+ specification).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProveMetrics {
    /// 1. Ordinary program lines of code (non-blank `.zil` runtime source ONLY; never subtracts `.zilp`).
    pub program_loc: usize,
    /// 2. Independent business specification lines of code (`#spec`, `#inv`, `#model`, `#protocol`).
    pub spec_loc: usize,
    /// 3. Manual proof lines of code (`#lemma` proof bodies, `#proof`, `#invariant`).
    pub manual_proof_loc: usize,
    /// 4. Auto-generated proof/VC lines (synthesized candidate invariants + SMT/Alethe proof steps).
    pub auto_generated_proof_loc: usize,
    /// 5. Domain-specific verifier adapter/template LOC (honest accounting, never hardcoded to 0 if present).
    pub verifier_adapter_loc: usize,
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
            return;
        }
        self.obligations.push(ObligationEntry {
            name,
            phase,
            status,
            detail,
            counterexample,
        });
    }

    /// Marks any pre-registered obligations matching `predicate` as resolved with `status`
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
    pub fn verdict(&self, level: VerificationLevel, strict: bool) -> ProveVerdict {
        if !self.failures.is_empty()
            || self
                .obligations
                .iter()
                .any(|o| o.status == ObligationStatus::Failed)
        {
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
        if level == VerificationLevel::Bounded {
            return ProveVerdict::BoundedPass;
        }
        ProveVerdict::Proved
    }

    /// Fail-closed check: returns `true` ONLY when `verdict == Proved` (zero failures,
    /// zero truncations, zero unknowns, zero unsupported clauses, zero unverified unsafe blocks,
    /// and in `--strict` mode zero unchecked SMT or bounded-only obligations).
    pub fn is_clean_for(&self, level: VerificationLevel, strict: bool) -> bool {
        self.verdict(level, strict) == ProveVerdict::Proved
    }

    /// Default fail-closed clean check for L3 non-strict unbounded verification.
    pub fn is_clean(&self) -> bool {
        self.is_clean_for(VerificationLevel::Smt, false)
    }

    pub fn total_proved(&self) -> usize {
        self.kernel_checked_lemmas.len()
            + self.smt_checked_proofs.len()
            + self.smt_trusted_vcs.len()
            + self.bounded_checks.len()
            + self.lean_checked_theorems.len()
            + self.unsafe_obligations.iter().filter(|u| u.proved).count()
    }

    pub fn to_json(
        &self,
        metrics: &ProveMetrics,
        level: VerificationLevel,
        strict: bool,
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
                format!(
                    "{{\"name\":{},\"phase\":{},\"status\":{},\"detail\":{},\"counterexample\":{}}}",
                    json_string(&o.name),
                    json_string(&o.phase),
                    json_string(o.status.as_str()),
                    json_string(&o.detail),
                    ce
                )
            })
            .collect();
        let failures_json: Vec<String> = self
            .failures
            .iter()
            .map(|f| {
                let ce = match &f.counterexample {
                    Some(c) => json_string(c),
                    None => "null".to_owned(),
                };
                format!(
                    "{{\"obligation\":{},\"phase\":{},\"reason\":{},\"counterexample\":{}}}",
                    json_string(&f.obligation),
                    json_string(&f.phase),
                    json_string(&f.reason),
                    ce
                )
            })
            .collect();
        format!(
            concat!(
                "{{\"status\":{},\"level\":{},\"strict\":{},",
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
                "\"obligations\":[{}],",
                "\"failures\":[{}]",
                "}},",
                "\"metrics\":{{",
                "\"program_loc\":{},",
                "\"spec_loc\":{},",
                "\"manual_proof_loc\":{},",
                "\"auto_generated_proof_loc\":{},",
                "\"verifier_adapter_loc\":{},",
                "\"unproved_obligations\":{},",
                "\"trusted_axioms\":{},",
                "\"prove_ms\":{}",
                "}}}}"
            ),
            json_string(verdict.as_str()),
            json_string(level.as_str()),
            strict,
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
            obligations_json.join(","),
            failures_json.join(","),
            metrics.program_loc,
            metrics.spec_loc,
            metrics.manual_proof_loc,
            metrics.auto_generated_proof_loc,
            metrics.verifier_adapter_loc,
            metrics.unproved_obligations,
            metrics.trusted_axioms,
            metrics.prove_ms
        )
    }
}
