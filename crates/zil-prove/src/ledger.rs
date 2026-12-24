//! Machine-audited `TrustLedger` and the mandatory 8-metric benchmark reporter.

use zil_base::json_string;

/// Four progressive verification levels (L1..L4) plus explicit L5 backend boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum VerificationLevel {
    /// L1: executable contracts / runtime checks.
    Runtime,
    /// L2: bounded symbolic checking over real Body IR (counterexample finding, 0 loop invariants).
    Bounded,
    /// L3: unbounded inductive SMT verification (optional `--strict` Alethe proof checking).
    Smt,
    /// L4: external Lean 4 proof export & 4-check Comparator verification.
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
pub struct FailureRecord {
    pub obligation: String,
    pub phase: String,
    pub reason: String,
    pub counterexample: Option<String>,
}

/// Complete, auditable trust boundary ledger emitted with every `ProvedModule`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrustLedger {
    /// Every `#axiom` active in the proof closure (never hidden).
    pub axioms: Vec<AxiomEntry>,
    /// Lemmas/laws checked directly by the internal K1–K8 proof kernel.
    pub kernel_checked_lemmas: Vec<ProofRecord>,
    /// VCs discharged by SMT with independently verified Alethe proof objects (`--strict`).
    pub smt_checked_proofs: Vec<ProofRecord>,
    /// VCs discharged by SMT solver verdict without external proof-object checking.
    pub smt_trusted_vcs: Vec<ProofRecord>,
    /// Bounded symbolic checks executed at L2.
    pub bounded_checks: Vec<ProofRecord>,
    /// External Lean 4 theorems verified by all 4 checks of the Lean Comparator.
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
    /// 1. Ordinary program lines of code (non-blank runtime source).
    pub program_loc: usize,
    /// 2. Independent business specification lines of code (`#spec`, `#inv`, `#model`, `#protocol`).
    pub spec_loc: usize,
    /// 3. Manual proof lines of code (`#lemma` proof bodies, `#proof`, `#invariant`).
    pub manual_proof_loc: usize,
    /// 4. Auto-generated proof/VC lines (synthesized candidate invariants + SMT/Alethe proof steps).
    pub auto_generated_proof_loc: usize,
    /// 5. Domain-specific verifier adapter LOC (honest accounting; 0 when fully generic).
    pub verifier_adapter_loc: usize,
    /// 6. Unproved obligations count (failed, unknown, or skipped).
    pub unproved_obligations: usize,
    /// 7. Trusted axioms count (`#axiom` + unverified unsafe escapes).
    pub trusted_axioms: usize,
    /// 8. Verification wall-clock time in milliseconds (`zil prove` only; normal `zil build` delta is 0).
    pub prove_ms: u64,
}

impl TrustLedger {
    pub fn is_clean(&self) -> bool {
        self.failures.is_empty()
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
                "\"kernel_checked_lemmas\":{},",
                "\"smt_checked_proofs\":{},",
                "\"smt_trusted_vcs\":{},",
                "\"bounded_checks\":{},",
                "\"lean_checked_theorems\":{},",
                "\"unsafe_obligations_proved\":{},",
                "\"unsafe_obligations_total\":{},",
                "\"compiler_backend_trust\":{},",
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
            if self.is_clean() {
                "\"Proved\""
            } else {
                "\"Failed\""
            },
            json_string(level.as_str()),
            strict,
            axioms_json.join(","),
            self.kernel_checked_lemmas.len(),
            self.smt_checked_proofs.len(),
            self.smt_trusted_vcs.len(),
            self.bounded_checks.len(),
            self.lean_checked_theorems.len(),
            self.unsafe_obligations.iter().filter(|u| u.proved).count(),
            self.unsafe_obligations.len(),
            json_string(&self.compiler_backend_trust),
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
