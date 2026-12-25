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
    ComparatorError, ExportedLeanTheorem, LeanProofReceipt, export_lean_module, run_lean_verifier,
    verify_lean_receipt,
};
pub use ledger::{
    AxiomEntry, FailureRecord, ObligationEntry, ObligationStatus, ProofRecord, ProveMetrics,
    ProveVerdict, TrustLedger, UnsafeObligationRecord, VerificationLevel,
};
pub use protocol::{
    DomainReadFootprint, ProtocolCheckOptions, check_domain_stability,
    extract_domain_read_footprint,
};
pub use smt::{SatStatus, SmtSolver, SmtVc, VacuityStatus, VcResult, check_vc};
pub use spec_ir::{
    SpecError, SpecModule, check_spec_fidelity, lower_spec_module, preregister_spec_obligations,
};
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
    pub fn verdict(&self) -> ProveVerdict {
        self.trust_ledger.verdict(self.level, self.strict)
    }

    pub fn is_proved(&self) -> bool {
        self.verdict() == ProveVerdict::Proved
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
            "L5-unverified-llvm-backend + std.*-runtime-ffi (Body IR -> LLVM IR -> clang/lld and embedded std.* runtime FFI are outside formal proof boundary; source-to-Body-IR fidelity checked by zil-check)"
                .to_owned(),
        ..TrustLedger::default()
    };

    // 1. Lower SpecIR and run independent content-level SpecIR fidelity check.
    let spec = match lower_spec_module(module_name, ast_mod, sidecar_items) {
        Ok(s) => s,
        Err(errs) => {
            for e in errs {
                ledger.record_obligation(
                    format!("spec_ir::{module_name}"),
                    "spec-lower",
                    ObligationStatus::Failed,
                    e.message.clone(),
                    None,
                );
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
        ledger.record_obligation(
            format!("spec_fidelity::{module_name}"),
            "spec-fidelity",
            ObligationStatus::Failed,
            e.message.clone(),
            None,
        );
        ledger.failures.push(FailureRecord {
            obligation: format!("spec_fidelity::{module_name}"),
            phase: "spec-fidelity".to_owned(),
            reason: e.message,
            counterexample: None,
        });
    }

    // 1b. Pre-register EVERY parsed formal obligation from SpecIR as `Unproved` BEFORE any
    //     verifier runs so NO formal clause or inline statement can ever be silently dropped!
    preregister_spec_obligations(&spec, &mut ledger);

    // 2. Minimal First-Class Proof Kernel (K1–K8).
    let _kernel_violations =
        check_proof_kernel(&spec, Some(verified), opts.solver, opts.strict, &mut ledger);

    let mut auto_proof_lines = 0usize;

    // 3. Generic Body IR classification + L1/L2/L3 functional, effect (`no_alloc`/`no_oom`),
    //    `no_trap`, and inline `#assert`/`#proof`/`#invariant` verification.
    let vopts = VerifyOptions {
        level: opts.level,
        bounded_steps: opts.bounded_steps,
        solver: opts.solver,
        strict: opts.strict,
    };
    let profiles =
        verify::verify_module_body_ir(verified, &spec, &vopts, &mut ledger, &mut auto_proof_lines);

    // 4. Generic `#protocol` Ghost State-Machine & Scoped 2-Step Domain Stability Verification.
    let popts = ProtocolCheckOptions {
        solver: opts.solver,
        strict: opts.strict,
        bounded_depth: (opts.level == VerificationLevel::Bounded).then_some(opts.bounded_steps),
        require_empty_catalog_done: opts.require_empty_catalog_done,
    };
    let _proto_vcs = protocol::verify_async_protocols(
        verified,
        ast_mod,
        &spec,
        &popts,
        &mut ledger,
        &mut auto_proof_lines,
    );

    // 5. Path-sensitive `unsafe` + `ghost linear` + `Drop` / call-site FFI verification.
    unsafe_drop::verify_unsafe_and_drop(
        verified,
        ast_mod,
        &spec,
        opts.solver,
        opts.strict,
        &mut ledger,
    );

    // 6. Level-4 Lean 4 export (if requested via `--export-lean DIR` or `--mode lean`)
    //    and real external `lean` execution in `--mode lean` (fail-closed if `lean` is absent
    //    OR if 0 Lean theorems were exported for a module with formal specs!).
    let lean_out_dir = opts.export_lean_dir.clone().or_else(|| {
        (opts.level == VerificationLevel::Lean)
            .then(|| std::env::temp_dir().join(format!("zil_lean_l4_{module_name}")))
    });
    let exported_lean = if let Some(dir) = &lean_out_dir {
        match export_lean_module(&spec, dir) {
            Ok(list) => list,
            Err(e) => {
                ledger.record_obligation(
                    format!("lean_export::{module_name}"),
                    "lean-export",
                    ObligationStatus::Failed,
                    e.clone(),
                    None,
                );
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

    if opts.level == VerificationLevel::Lean {
        if exported_lean.is_empty() {
            ledger.record_obligation(
                format!("lean_coverage::{module_name}"),
                "lean4-comparator",
                ObligationStatus::Unsupported,
                format!(
                    "L4 Lean external verification requested for `{module_name}`, but 0 Lean theorems were exported/verified (function `#spec` obligations are not yet exported to Lean 4)"
                ),
                None,
            );
        }
        for thm in &exported_lean {
            match run_lean_verifier(thm) {
                Ok((_, rec)) => {
                    ledger.record_obligation(
                        rec.obligation.clone(),
                        "lean4-comparator",
                        ObligationStatus::ProvedLeanExternal,
                        format!(
                            "verified by real `lean` execution on {}",
                            thm.file_path.display()
                        ),
                        None,
                    );
                    ledger.lean_checked_theorems.push(rec);
                }
                Err(ComparatorError::LeanBinaryNotFound { detail }) => {
                    ledger.record_obligation(
                        format!("lean::{}", thm.name),
                        "lean4-comparator",
                        ObligationStatus::Unsupported,
                        format!(
                            "L4 Lean external verification incomplete: {detail} (exported {})",
                            thm.file_path.display()
                        ),
                        None,
                    );
                }
                Err(err) => {
                    ledger.record_obligation(
                        format!("lean::{}", thm.name),
                        "lean4-comparator",
                        ObligationStatus::Failed,
                        err.to_string(),
                        None,
                    );
                    ledger.failures.push(FailureRecord {
                        obligation: format!("lean::{}", thm.name),
                        phase: "lean4-comparator".to_owned(),
                        reason: err.to_string(),
                        counterexample: None,
                    });
                }
            }
        }
    }

    // 7. Compute exact, honest 8-metric scorecard.
    // `raw_source` contains ONLY `.zil` source files (never `.zilp` sidecars), so subtract
    // ONLY `spec.inline_formal_loc` (formal lines inside `.zil`), NEVER `.zilp` lines!
    let total_non_empty = raw_source
        .lines()
        .filter(|l| {
            let t = l.trim();
            !t.is_empty() && !t.starts_with("//")
        })
        .count();
    let program_loc = total_non_empty.saturating_sub(spec.inline_formal_loc);
    // Zero benchmark-specific adapter LOC: all contract & `#protocol` verification is now
    // performed generically by `verify.rs` and `protocol.rs` with zero app-specific dispatch.
    let verifier_adapter_loc = 0usize;
    let unproved_obligations = ledger.incomplete_or_failed_count(opts.strict);
    let metrics = ProveMetrics {
        program_loc,
        spec_loc: spec.spec_loc,
        manual_proof_loc: spec.manual_proof_loc,
        auto_generated_proof_loc: auto_proof_lines,
        verifier_adapter_loc,
        unproved_obligations,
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
