//! `zil-prove`: Layer-2 First-Class Formal Verification Engine for ZIL.
//!
//! Architectural boundaries (strictly enforced by `policy/dependencies.json`):
//! - Consumes ONLY Layer-1's `zil_check::VerifiedModule` plus unstripped `zil_syntax::ast::Module`
//!   and optional `.zilp` proof sidecars.
//! - NEVER depended on by `zil-check`, `zil-solve`, `zil-typeck`, or any backend — guaranteeing
//!   **zero impact on normal compilation** (`zil check` / `zil build`).
//! - NEVER grants Layer-1 memory-safety authority (`Proof<P>` cannot expand borrow acceptance;
//!   only Layer-1 `ArithCert` independently verified by `zil-check` may do so).
//! - Emits a complete, auditable [`ProvedModule`] containing [`TrustLedger`] and the mandatory
//!   8-metric [`ProveMetrics`] scorecard.

#![forbid(unsafe_code)]

pub mod alethe;
pub mod classify;
pub mod kernel;
pub mod lean_comparator;
pub mod ledger;
pub mod protocol;
pub mod smt;
pub mod spec_ir;
pub mod unsafe_drop;
pub mod verify;

use std::path::PathBuf;
use std::time::Instant;
use zil_check::VerifiedModule;
use zil_syntax::ast::{FormalItem, Module};

pub use classify::{ArithTrapSite, FnSemanticProfile, classify_module};
pub use kernel::{
    KernelViolation, StateVersionTracker, check_k3_strict_positivity, check_proof_kernel,
};
pub use lean_comparator::{
    ComparatorError, ExportedLeanTheorem, LeanProofReceipt, export_lean_module, verify_lean_receipt,
};
pub use ledger::{
    AxiomEntry, FailureRecord, ProofRecord, ProveMetrics, TrustLedger, UnsafeObligationRecord,
    VerificationLevel,
};
pub use protocol::{
    DomainReadFootprint, ExtractedProducerModel, ProtocolCheckOptions, check_domain_stability,
    extract_domain_read_footprint, extract_producer_from_body_ir,
    verify_three_party_chunk_protocol,
};
pub use smt::{SatStatus, SmtSolver, SmtVc, VacuityStatus, VcResult, check_vc};
pub use spec_ir::{SpecError, SpecModule, check_spec_fidelity, lower_spec_module};
pub use verify::{
    BorrowId, DomainHeap, GhostAllocId, LogicPlacePath, ProphecyStore, VerifyOptions,
};

#[derive(Clone, Debug)]
pub struct ProveOptions {
    pub level: VerificationLevel,
    pub bounded_steps: usize,
    pub solver: SmtSolver,
    pub strict: bool,
    pub export_lean_dir: Option<PathBuf>,
    pub require_empty_catalog_done: bool,
}

impl Default for ProveOptions {
    fn default() -> Self {
        Self {
            level: VerificationLevel::Smt,
            bounded_steps: 12,
            solver: SmtSolver::Z3,
            strict: false,
            export_lean_dir: None,
            require_empty_catalog_done: true,
        }
    }
}

/// Complete output of Layer-2 verification: `VerifiedModule` provenance + `SpecIR` +
/// semantic classification + exported Lean theorems + `TrustLedger` + 8-metric scorecard.
#[derive(Clone, Debug)]
pub struct ProvedModule {
    pub module_name: String,
    pub level: VerificationLevel,
    pub strict: bool,
    pub profiles: Vec<FnSemanticProfile>,
    pub exported_lean: Vec<ExportedLeanTheorem>,
    pub trust_ledger: TrustLedger,
    pub metrics: ProveMetrics,
}

impl ProvedModule {
    pub fn is_proved(&self) -> bool {
        self.trust_ledger.is_clean()
    }
}

/// Runs the complete Layer-2 formal verification pipeline over a verified module,
/// its unstripped source AST, raw source text (for accurate LOC metrics), and optional
/// `.zilp` sidecar formal items.
pub fn prove_module(
    module_name: &str,
    verified: &VerifiedModule,
    ast_mod: &Module,
    raw_source: &str,
    sidecar_items: &[FormalItem],
    opts: &ProveOptions,
) -> ProvedModule {
    let start = Instant::now();
    let mut ledger = TrustLedger {
        compiler_backend_trust:
            "L5-unverified-llvm-backend (Body IR -> LLVM IR -> clang/lld is outside formal proof boundary; source-to-Body-IR fidelity checked by zil-check)"
                .to_owned(),
        ..TrustLedger::default()
    };

    // 1. Lower SpecIR and run independent SpecIR fidelity check.
    let spec = match lower_spec_module(module_name, ast_mod, sidecar_items) {
        Ok(s) => s,
        Err(errs) => {
            for e in errs {
                ledger.failures.push(FailureRecord {
                    obligation: format!("spec_ir::{module_name}"),
                    phase: "spec-lower".to_owned(),
                    reason: e.message,
                    counterexample: None,
                });
            }
            SpecModule {
                module_name: module_name.to_owned(),
                ..SpecModule::default()
            }
        }
    };
    if ledger.failures.is_empty()
        && let Err(e) = check_spec_fidelity(ast_mod, sidecar_items, &spec)
    {
        ledger.failures.push(FailureRecord {
            obligation: format!("spec_fidelity::{module_name}"),
            phase: "spec-fidelity".to_owned(),
            reason: e.message,
            counterexample: None,
        });
    }

    // 2. Minimal First-Class Proof Kernel (K1–K8).
    let _kernel_violations =
        check_proof_kernel(&spec, Some(verified), opts.solver, opts.strict, &mut ledger);

    let mut auto_proof_lines = 0usize;

    // 3. Body IR classification + L1/L2/L3 functional & `no_trap` verification.
    let vopts = VerifyOptions {
        level: opts.level,
        bounded_steps: opts.bounded_steps,
        solver: opts.solver,
        strict: opts.strict,
    };
    let profiles =
        verify::verify_module_body_ir(verified, &spec, &vopts, &mut ledger, &mut auto_proof_lines);

    // 4. 3-Party Async Protocol & 2-Step Domain Stability Verification.
    let popts = ProtocolCheckOptions {
        solver: opts.solver,
        strict: opts.strict,
        bounded_depth: (opts.level == VerificationLevel::Bounded).then_some(opts.bounded_steps),
        require_empty_catalog_done: opts.require_empty_catalog_done,
    };
    let _proto_vcs = protocol::verify_async_protocols(
        verified,
        &spec,
        &popts,
        &mut ledger,
        &mut auto_proof_lines,
    );

    // 5. Sequential `unsafe` + `ghost linear` + `Drop` / FFI `RawBufPerm` verification.
    unsafe_drop::verify_unsafe_and_drop(verified, &spec, opts.solver, opts.strict, &mut ledger);

    // 6. Level-4 Lean 4 export (if requested via `--export-lean DIR`).
    let exported_lean = if let Some(dir) = &opts.export_lean_dir {
        match export_lean_module(&spec, dir) {
            Ok(list) => list,
            Err(e) => {
                ledger.failures.push(FailureRecord {
                    obligation: format!("lean_export::{module_name}"),
                    phase: "lean-export".to_owned(),
                    reason: e,
                    counterexample: None,
                });
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };

    // 7. Compute exact, honest 8-metric scorecard.
    let total_non_empty = raw_source
        .lines()
        .filter(|l| {
            let t = l.trim();
            !t.is_empty() && !t.starts_with("//")
        })
        .count();
    let formal_total = spec.spec_loc + spec.manual_proof_loc;
    let program_loc = total_non_empty.saturating_sub(formal_total);
    let metrics = ProveMetrics {
        program_loc,
        spec_loc: spec.spec_loc,
        manual_proof_loc: spec.manual_proof_loc,
        auto_generated_proof_loc: auto_proof_lines,
        verifier_adapter_loc: 0,
        unproved_obligations: ledger.failures.len(),
        trusted_axioms: ledger.axioms.len(),
        prove_ms: start.elapsed().as_millis() as u64,
    };

    ProvedModule {
        module_name: module_name.to_owned(),
        level: opts.level,
        strict: opts.strict,
        profiles,
        exported_lean,
        trust_ledger: ledger,
        metrics,
    }
}
