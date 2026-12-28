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
pub mod cancel;
pub mod classify;
pub mod expr;
pub mod kernel;
pub mod lean_comparator;
pub mod ledger;
pub mod protocol;
pub mod reuse;
pub mod smt;
pub mod spec_ir;
pub mod sym_exec;
pub mod unsafe_drop;
pub mod verify;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Instant;
use zil_base::{CancellationToken, Fingerprint, Span};
use zil_check::VerifiedModule;
use zil_syntax::ast::{FormalItem, Module};

pub use cancel::is_prove_cancelled;
pub use classify::{ArithTrapSite, FnSemanticProfile, classify_module};
pub use kernel::{
    KernelViolation, StateVersionTracker, check_k3_strict_positivity, check_proof_kernel,
    check_proof_kernel_with_cache,
};
pub use lean_comparator::{
    ComparatorError, ExportedLeanTheorem, LeanProofReceipt, export_lean_module, lean_cache_key,
    live_lean_version, resolve_lean_binary, run_lean_verifier, run_lean_verifier_with_bin,
    run_lean_verifier_with_bin_and_cache, run_lean_verifier_with_cache, verify_lean_receipt,
};
pub use ledger::{
    AxiomEntry, FailureKind, FailureRecord, ObligationEntry, ObligationSpans, ObligationStatus,
    ProofRecord, ProveMetrics, ProveVerdict, StabilityAssumption, TrustLedger,
    UnsafeObligationRecord, VerificationLevel,
};
pub use protocol::{
    DomainReadFootprint, ProtocolCheckOptions, check_domain_stability,
    extract_domain_read_footprint,
};
pub use reuse::{
    CachedProofArtifact, CrossProcessReplayCache, LemmaDepSummary, ObservedProofDep,
    ObservedProofGoal, OwnerDependencySlice, PROOF_CACHE_ABI_VERSION, PROOF_ENCODER_VERSION,
    PROOF_KERNEL_VERSION, ProofCacheKey, ProofGoalKey, ProofOrigin, ProofReuseCache,
    ProofReuseStats, ProofValueContext, ProofWireError, SessionProofCache,
    aggregate_unbounded_proved_goals, canonical_premise_fp, canonical_vc_fp,
    compute_fn_dependency_slice, compute_law_dependency_slice, compute_lean_dependency_slice,
    compute_lemma_dependency_slice, compute_protocol_dependency_slice, count_revoked_goals,
    decode_replayable_artifact, encode_replayable_artifact, expected_asserts_fp, goal_result_fp,
    is_pure_inlinable_ir_fn, normalize_pointer_width, premise_cache_key,
    status_is_unbounded_proved,
};
pub use smt::{
    SatStatus, SmtSolver, SmtVc, VacuityStatus, VcResult, check_vc, check_vc_with_cache,
    check_vc_with_context, live_solver_version, smt_wrap_int, smt_wrap_int_for_width,
};
pub use spec_ir::{
    SpecError, SpecModule, check_spec_fidelity, check_spec_fidelity_with_source, lower_spec_module,
    lower_spec_module_with_source, preregister_spec_obligations,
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
    pub lean_bin_override: Option<PathBuf>,
    pub require_empty_catalog_done: bool,
    pub pointer_width: u32,
    pub cancel: Option<CancellationToken>,
}

impl Default for ProveOptions {
    fn default() -> Self {
        Self {
            level: VerificationLevel::Smt,
            bounded_steps: 12,
            solver: SmtSolver::Z3,
            strict: false,
            export_lean_dir: None,
            lean_bin_override: None,
            require_empty_catalog_done: true,
            pointer_width: 64,
            cancel: None,
        }
    }
}

/// Complete output of Layer-2 verification: `VerifiedModule` provenance + `SpecIR` +
/// semantic classification + exported Lean theorems + `TrustLedger` + 8-metric scorecard +
/// incremental proof reuse telemetry & observed proof goals.
#[derive(Clone, Debug)]
pub struct ProvedModule {
    pub module_name: String,
    pub level: VerificationLevel,
    pub strict: bool,
    pub profiles: Vec<FnSemanticProfile>,
    pub exported_lean: Vec<ExportedLeanTheorem>,
    pub trust_ledger: TrustLedger,
    pub metrics: ProveMetrics,
    pub reuse_stats: ProofReuseStats,
    pub observed_goals: Vec<ObservedProofGoal>,
}

impl ProvedModule {
    pub fn verdict(&self) -> ProveVerdict {
        self.trust_ledger.verdict(self.level, self.strict)
    }

    pub fn is_proved(&self) -> bool {
        self.verdict() == ProveVerdict::Proved
    }
}

/// One unstripped user source module plus its paired `.zilp` sidecar items.
#[derive(Clone, Copy, Debug)]
pub struct ProveModuleInput<'a> {
    /// Logical module path (`""` for entry module, `"a"` or `"pkg.sub"` for imported modules).
    pub logical_path: &'a str,
    pub ast: &'a Module,
    pub raw_source: &'a str,
    pub sidecar_items: &'a [FormalItem],
}

/// Runs the complete Layer-2 formal verification pipeline over a single verified module,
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
    prove_module_with_cache(
        module_name,
        verified,
        ast_mod,
        raw_source,
        sidecar_items,
        opts,
        None,
    )
}

/// Runs Layer-2 formal verification over a single verified module with an optional
/// [`ProofReuseCache`] for incremental proof replay and dependency cutoff.
pub fn prove_module_with_cache(
    module_name: &str,
    verified: &VerifiedModule,
    ast_mod: &Module,
    raw_source: &str,
    sidecar_items: &[FormalItem],
    opts: &ProveOptions,
    cache: Option<&dyn ProofReuseCache>,
) -> ProvedModule {
    let single = [ProveModuleInput {
        logical_path: "",
        ast: ast_mod,
        raw_source,
        sidecar_items,
    }];
    prove_program_with_cache(module_name, verified, &single, opts, cache)
}

/// Runs the complete Layer-2 formal verification pipeline over a multi-module verified
/// program with strict per-module grouping: each module's `.zil` AST and `.zilp` sidecar
/// items are lowered, fidelity-checked, orphan-checked, and module-qualified independently
/// before entering the unified prover (never merging raw ASTs or source text across modules).
pub fn prove_program(
    module_name: &str,
    verified: &VerifiedModule,
    modules: &[ProveModuleInput<'_>],
    opts: &ProveOptions,
) -> ProvedModule {
    prove_program_with_cache(module_name, verified, modules, opts, None)
}

/// Runs the complete Layer-2 formal verification pipeline with incremental proof reuse,
/// per-owner dependency slicing, trust-isolated evidence replay, and revocation accounting.
pub fn prove_program_with_cache(
    module_name: &str,
    verified: &VerifiedModule,
    modules: &[ProveModuleInput<'_>],
    opts: &ProveOptions,
    cache: Option<&dyn ProofReuseCache>,
) -> ProvedModule {
    zil_base::telemetry::record_prover_call();
    let _cancel_scope = cancel::ActiveCancelScope::enter(opts.cancel.as_ref());
    let vc_metrics_scope = smt::VcMetricScope::begin();
    let start = Instant::now();
    let pw = normalize_pointer_width(opts.pointer_width);
    let mut reuse_stats = ProofReuseStats::default();
    let mut observed_goals: Vec<ObservedProofGoal> = Vec::new();
    let mut ledger = TrustLedger {
        compiler_backend_trust:
            "L5-unverified-llvm-backend + std.*-runtime-ffi (Body IR -> LLVM IR -> clang/lld and embedded std.* runtime FFI are outside formal proof boundary; source-to-Body-IR fidelity checked by zil-check)"
                .to_owned(),
        ..TrustLedger::default()
    };

    if is_prove_cancelled() {
        ledger.cancelled = true;
        return ProvedModule {
            module_name: module_name.to_owned(),
            level: opts.level,
            strict: opts.strict,
            profiles: Vec::new(),
            exported_lean: Vec::new(),
            trust_ledger: ledger,
            metrics: ProveMetrics {
                prove_ms: start.elapsed().as_millis() as u64,
                ..ProveMetrics::default()
            },
            reuse_stats,
            observed_goals,
        };
    }

    // 1. Lower SpecIR and run independent content-level SpecIR fidelity check PER MODULE.
    let mut spec = SpecModule {
        module_name: module_name.to_owned(),
        ..SpecModule::default()
    };
    let mut total_non_empty = 0usize;
    let mut ast_modules: Vec<(&str, &Module)> = Vec::with_capacity(modules.len());

    for m in modules {
        ast_modules.push((m.logical_path, m.ast));
        total_non_empty += m
            .raw_source
            .lines()
            .filter(|l| {
                let t = l.trim();
                !t.is_empty() && !t.starts_with("//")
            })
            .count();

        let mod_label = if m.logical_path.is_empty() {
            module_name
        } else {
            m.logical_path
        };
        let mut mod_spec =
            match lower_spec_module_with_source(mod_label, m.ast, m.raw_source, m.sidecar_items) {
                Ok(s) => s,
                Err(errs) => {
                    for e in errs {
                        let ob = format!("spec_ir::{mod_label}");
                        ledger.record_obligation(
                            ob.clone(),
                            "spec-lower",
                            ObligationStatus::Failed,
                            e.message.clone(),
                            None,
                        );
                        ledger.record_spans(ob.clone(), e.span, None);
                        ledger.failures.push(FailureRecord {
                            obligation: ob.clone(),
                            owner: Some(mod_label.to_owned()),
                            clause: Some(ob),
                            path_id: None,
                            phase: "spec-lower".to_owned(),
                            kind: FailureKind::SpecOrInputError,
                            reason: e.message,
                            counterexample: None,
                        });
                    }
                    continue;
                }
            };
        if let Err(e) =
            check_spec_fidelity_with_source(m.ast, m.raw_source, m.sidecar_items, &mod_spec)
        {
            let ob = format!("spec_fidelity::{mod_label}");
            ledger.record_obligation(
                ob.clone(),
                "spec-fidelity",
                ObligationStatus::Failed,
                e.message.clone(),
                None,
            );
            ledger.record_spans(ob.clone(), e.span, None);
            ledger.failures.push(FailureRecord {
                obligation: ob.clone(),
                owner: Some(mod_label.to_owned()),
                clause: Some(ob),
                path_id: None,
                phase: "spec-fidelity".to_owned(),
                kind: FailureKind::SpecOrInputError,
                reason: e.message,
                counterexample: None,
            });
            continue;
        }
        mod_spec.qualify_for_module(m.logical_path);
        spec.merge_from(mod_spec);
    }

    for (ci, reason) in spec.merge_collisions.iter().enumerate() {
        let ob = format!("spec_collision::{module_name}::{ci}");
        ledger.record_obligation(
            ob.clone(),
            "spec-lower",
            ObligationStatus::Failed,
            reason.clone(),
            None,
        );
        ledger.failures.push(FailureRecord {
            obligation: ob.clone(),
            owner: Some(module_name.to_owned()),
            clause: Some(ob),
            path_id: None,
            phase: "spec-lower".to_owned(),
            kind: FailureKind::SpecOrInputError,
            reason: reason.clone(),
            counterexample: None,
        });
    }

    // 1b. Pre-register EVERY parsed formal obligation from SpecIR as `Unproved` BEFORE any
    //     verifier runs so NO formal clause or inline statement can ever be silently dropped!
    preregister_spec_obligations(&spec, &mut ledger);

    let mut auto_proof_lines = 0usize;
    let mut profiles = Vec::new();
    let mut exported_lean = Vec::new();

    // 2. Minimal First-Class Proof Kernel (K1–K8) with incremental lemma/law reuse.
    let lemma_summaries = if !is_prove_cancelled() {
        let (_kernel_violations, summaries) = check_proof_kernel_with_cache(
            &spec,
            Some(verified),
            opts.solver,
            opts.strict,
            pw,
            &mut ledger,
            cache,
            &mut reuse_stats,
            &mut observed_goals,
        );
        summaries
    } else {
        std::collections::BTreeMap::new()
    };

    // 3. THE ONE Unified Body-IR Symbolic Execution Engine (R1–R10).
    if !is_prove_cancelled() {
        let vopts = VerifyOptions {
            level: opts.level,
            bounded_steps: opts.bounded_steps,
            solver: opts.solver,
            strict: opts.strict,
            pointer_width: pw,
        };
        profiles = sym_exec::verify_module_unified_spec_with_cache(
            verified,
            &spec,
            &vopts,
            &lemma_summaries,
            &mut ledger,
            &mut auto_proof_lines,
            cache,
            &mut reuse_stats,
            &mut observed_goals,
        );
    }

    // 5. Path-sensitive `unsafe` + `ghost linear` + `Drop` / call-site FFI verification (per-module AST lookup).
    if !is_prove_cancelled() {
        unsafe_drop::verify_unsafe_and_drop_modules_with_cache(
            verified,
            &ast_modules,
            &spec,
            opts.solver,
            opts.strict,
            pw,
            &lemma_summaries,
            &mut ledger,
            cache,
            &mut reuse_stats,
            &mut observed_goals,
        );
    }

    // 6. Level-4 Lean 4 export (if requested via `--export-lean DIR` or `--mode lean`)
    //    and real external `lean` execution in `--mode lean` (fail-closed if `lean` is absent
    //    OR if 0 Lean theorems were exported for a module with formal specs!).
    if !is_prove_cancelled() {
        let lean_out_dir = opts.export_lean_dir.clone().or_else(|| {
            if opts.level == VerificationLevel::Lean {
                use std::sync::atomic::{AtomicU64, Ordering};
                static LEAN_DIR_SEQ: AtomicU64 = AtomicU64::new(1);
                let seq = LEAN_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
                Some(std::env::temp_dir().join(format!(
                    "zil_lean_l4_{module_name}_{}_{seq}",
                    std::process::id()
                )))
            } else {
                None
            }
        });
        exported_lean = if let Some(dir) = &lean_out_dir {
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
                    let ob = format!("lean_export::{module_name}");
                    ledger.failures.push(FailureRecord {
                        obligation: ob.clone(),
                        owner: Some(module_name.to_owned()),
                        clause: Some(ob),
                        path_id: None,
                        phase: "lean-export".to_owned(),
                        kind: FailureKind::SpecOrInputError,
                        reason: e,
                        counterexample: None,
                    });
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };

        if opts.level == VerificationLevel::Lean && !is_prove_cancelled() {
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
            let lean_ver = live_lean_version();
            for thm in &exported_lean {
                if is_prove_cancelled() {
                    break;
                }
                let lean_slice = compute_lean_dependency_slice(thm, &spec, lean_ver, pw);
                let lean_goal = ProofGoalKey {
                    owner_def: lean_slice.owner_def.clone(),
                    program_point: "lean_export".to_owned(),
                    obligation_kind: "lean_theorem".to_owned(),
                    path_id: thm.name.clone(),
                    exit_phase: "lean4-comparator".to_owned(),
                };
                match lean_comparator::run_lean_verifier_with_bin_and_cache(
                    thm,
                    opts.lean_bin_override.as_deref(),
                    cache,
                    Some(&mut reuse_stats),
                ) {
                    Ok((_, rec)) => {
                        let origin = rec.origin;
                        let steps = rec.steps;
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
                        observed_goals.push(ObservedProofGoal {
                            owner_def: lean_slice.owner_def,
                            goal_key: lean_goal,
                            contract_fp: lean_slice.contract_fp,
                            result_fp: goal_result_fp(
                                ObligationStatus::ProvedLeanExternal,
                                true,
                                steps,
                            ),
                            dependency_slice_fp: lean_slice.dependency_slice_fp,
                            deps: lean_slice.deps,
                            status: ObligationStatus::ProvedLeanExternal,
                            origin,
                        });
                    }
                    Err(ComparatorError::LeanBinaryNotFound { detail }) => {
                        ledger.record_obligation(
                            format!("lean::{}", thm.name),
                            "lean4-comparator",
                            ObligationStatus::ToolUnavailable,
                            format!(
                                "L4 Lean external verification incomplete: {detail} (exported {})",
                                thm.file_path.display()
                            ),
                            None,
                        );
                        observed_goals.push(ObservedProofGoal {
                            owner_def: lean_slice.owner_def,
                            goal_key: lean_goal,
                            contract_fp: lean_slice.contract_fp,
                            result_fp: goal_result_fp(ObligationStatus::ToolUnavailable, false, 0),
                            dependency_slice_fp: lean_slice.dependency_slice_fp,
                            deps: lean_slice.deps,
                            status: ObligationStatus::ToolUnavailable,
                            origin: ProofOrigin::Uncovered,
                        });
                    }
                    Err(ComparatorError::Cancelled) => {
                        ledger.cancelled = true;
                        break;
                    }
                    Err(ComparatorError::Timeout { detail }) => {
                        ledger.record_obligation(
                            format!("lean::{}", thm.name),
                            "lean4-comparator",
                            ObligationStatus::Timeout,
                            format!(
                                "L4 Lean external verification timed out: {detail} (exported {})",
                                thm.file_path.display()
                            ),
                            None,
                        );
                        observed_goals.push(ObservedProofGoal {
                            owner_def: lean_slice.owner_def,
                            goal_key: lean_goal,
                            contract_fp: lean_slice.contract_fp,
                            result_fp: goal_result_fp(ObligationStatus::Timeout, false, 0),
                            dependency_slice_fp: lean_slice.dependency_slice_fp,
                            deps: lean_slice.deps,
                            status: ObligationStatus::Timeout,
                            origin: ProofOrigin::Uncovered,
                        });
                    }
                    Err(err) => {
                        if is_prove_cancelled() {
                            ledger.cancelled = true;
                            break;
                        }
                        let kind = match &err {
                            ComparatorError::LeanBinaryNotFound { .. } => {
                                FailureKind::ToolUnavailable
                            }
                            ComparatorError::NonZeroExit { .. }
                            | ComparatorError::Timeout { .. }
                            | ComparatorError::Cancelled => FailureKind::SolverError,
                            _ => FailureKind::ProofCheckRejected,
                        };
                        ledger.record_obligation(
                            format!("lean::{}", thm.name),
                            "lean4-comparator",
                            ObligationStatus::Failed,
                            err.to_string(),
                            None,
                        );
                        let ob = format!("lean::{}", thm.name);
                        ledger.failures.push(FailureRecord {
                            obligation: ob.clone(),
                            owner: Some(thm.name.clone()),
                            clause: Some(ob),
                            path_id: None,
                            phase: "lean4-comparator".to_owned(),
                            kind,
                            reason: err.to_string(),
                            counterexample: None,
                        });
                        observed_goals.push(ObservedProofGoal {
                            owner_def: lean_slice.owner_def,
                            goal_key: lean_goal,
                            contract_fp: lean_slice.contract_fp,
                            result_fp: goal_result_fp(ObligationStatus::Failed, false, 0),
                            dependency_slice_fp: lean_slice.dependency_slice_fp,
                            deps: lean_slice.deps,
                            status: ObligationStatus::Failed,
                            origin: ProofOrigin::Fresh,
                        });
                    }
                }
            }
        }
    }

    let cancelled = is_prove_cancelled();
    if cancelled {
        ledger.cancelled = true;
    }

    // 6b. Record `vc_uncovered` for every obligation ending in Unproved/Unsupported/Unknown/Truncated
    //     and compute `revoked_obligations` against any prior session goal snapshot (never commit if cancelled!).
    let mut observed_kinds: BTreeSet<String> = observed_goals
        .iter()
        .map(|g| g.goal_key.obligation_kind.clone())
        .collect();
    for ob in &ledger.obligations {
        if matches!(
            ob.status,
            ObligationStatus::Unproved
                | ObligationStatus::Unsupported
                | ObligationStatus::Unknown
                | ObligationStatus::Timeout
                | ObligationStatus::ToolUnavailable
                | ObligationStatus::Truncated
        ) {
            reuse_stats.vc_uncovered += 1;
            if observed_kinds.insert(ob.name.clone()) {
                let fp = Fingerprint::of(ob.name.as_bytes());
                observed_goals.push(ObservedProofGoal {
                    owner_def: ob.name.clone(),
                    goal_key: ProofGoalKey {
                        owner_def: ob.name.clone(),
                        program_point: ob.phase.clone(),
                        obligation_kind: ob.name.clone(),
                        path_id: "uncovered".to_owned(),
                        exit_phase: ob.phase.clone(),
                    },
                    contract_fp: fp,
                    result_fp: goal_result_fp(ob.status, false, 0),
                    dependency_slice_fp: fp,
                    deps: Vec::new(),
                    status: ob.status,
                    origin: ProofOrigin::Uncovered,
                });
            }
        }
    }

    if !cancelled
        && let Some(c) = cache
    {
        if let Some(prev_proved) = c.get_module_goals(module_name) {
            reuse_stats.revoked_obligations += count_revoked_goals(&prev_proved, &observed_goals);
        }
        let currently_proved = aggregate_unbounded_proved_goals(&observed_goals);
        c.put_module_goals(module_name, currently_proved);
    }

    // 6c. Attach exact `.zil`/`.zilp` contract clause spans and `.zil` program-point spans
    //     to every registered obligation and failure without inventing unavailable locations.
    attach_source_spans(&mut ledger, &spec, modules);

    ledger.reuse_stats = reuse_stats.clone();

    // 7. Compute honest, call-site-measured proof scorecard.
    // `raw_source` contains ONLY `.zil` source files (never `.zilp` sidecars), so subtract
    // ONLY `spec.inline_formal_loc` (formal lines inside `.zil`), NEVER `.zilp` lines!
    let program_loc = total_non_empty.saturating_sub(spec.inline_formal_loc);
    let vc_metrics = vc_metrics_scope.elapsed();
    let generated_smt_lines = vc_metrics.generated_smt_lines.max(auto_proof_lines);
    let exported_lean_lines: usize = exported_lean
        .iter()
        .map(|t| {
            t.lean_source
                .lines()
                .filter(|l| !l.trim().is_empty())
                .count()
        })
        .sum();
    let alethe_proof_steps: usize = ledger.smt_checked_proofs.iter().map(|r| r.steps).sum();
    let kernel_proof_steps: usize = ledger.kernel_checked_lemmas.iter().map(|r| r.steps).sum();
    let unproved_obligations = ledger.incomplete_or_failed_count(opts.strict);
    let metrics = ProveMetrics {
        program_loc,
        spec_loc: spec.spec_loc,
        manual_proof_loc: spec.manual_proof_loc,
        auto_generated_proof_loc: generated_smt_lines + exported_lean_lines,
        generated_vc_count: vc_metrics.generated_vc_count,
        generated_smt_lines,
        exported_lean_lines,
        alethe_proof_steps,
        kernel_proof_steps,
        // Never hardcode `0usize` at runtime: adapter-free verifier invariants are
        // verified by explicit static source audits instead of a runtime constant.
        verifier_adapter_loc: None,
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
        reuse_stats,
        observed_goals,
    }
}

fn collect_fn_spans(modules: &[ProveModuleInput<'_>]) -> std::collections::BTreeMap<String, Span> {
    let mut map = std::collections::BTreeMap::new();
    for m in modules {
        for item in &m.ast.items {
            match &item.kind {
                zil_syntax::ast::ItemKind::Function(f) => {
                    map.entry(f.name.clone()).or_insert(f.span);
                    if !m.logical_path.is_empty() {
                        map.insert(format!("{}.{}", m.logical_path, f.name), f.span);
                    }
                }
                zil_syntax::ast::ItemKind::Aggregate(agg) => {
                    for mi in &agg.methods {
                        if let zil_syntax::ast::ItemKind::Function(mf) = &mi.kind {
                            let dotted = format!("{}.{}", agg.name, mf.name);
                            map.entry(dotted.clone()).or_insert(mf.span);
                            map.entry(mf.name.clone()).or_insert(mf.span);
                            if !m.logical_path.is_empty() {
                                map.insert(format!("{}.{dotted}", m.logical_path), mf.span);
                            }
                        }
                    }
                }
                zil_syntax::ast::ItemKind::Impl(imp) => {
                    let target_name = match &imp.target.kind {
                        zil_syntax::ast::TypeKind::Named { path, .. } => {
                            path.last().cloned().unwrap_or_default()
                        }
                        _ => String::new(),
                    };
                    for mi in &imp.members {
                        if let zil_syntax::ast::ItemKind::Function(mf) = &mi.kind {
                            if !target_name.is_empty() {
                                let dotted = format!("{target_name}.{}", mf.name);
                                map.entry(dotted.clone()).or_insert(mf.span);
                                if !m.logical_path.is_empty() {
                                    map.insert(format!("{}.{dotted}", m.logical_path), mf.span);
                                }
                            }
                            map.entry(mf.name.clone()).or_insert(mf.span);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    map
}

fn attach_source_spans(
    ledger: &mut TrustLedger,
    spec: &SpecModule,
    modules: &[ProveModuleInput<'_>],
) {
    let fn_spans = collect_fn_spans(modules);
    let mut clause_by_owner: std::collections::BTreeMap<String, Span> =
        std::collections::BTreeMap::new();
    for s in &spec.specs {
        let joined = s.target.join(".");
        clause_by_owner.entry(joined.clone()).or_insert(s.span);
        if let Some(last) = s.target.last() {
            clause_by_owner.entry(last.clone()).or_insert(s.span);
        }
    }
    for inv in &spec.invs {
        clause_by_owner
            .entry(inv.target.join("."))
            .or_insert(inv.span);
    }
    for lem in &spec.lemmas {
        clause_by_owner.entry(lem.name.clone()).or_insert(lem.span);
    }
    for law in &spec.laws {
        clause_by_owner.entry(law.name.clone()).or_insert(law.span);
    }
    for proto in &spec.protocols {
        clause_by_owner
            .entry(proto.name.clone())
            .or_insert(proto.span);
    }
    for prf in &spec.proofs {
        clause_by_owner
            .entry(prf.target.join("."))
            .or_insert(prf.span);
    }
    for ax in &spec.axioms {
        clause_by_owner.entry(ax.name.clone()).or_insert(ax.span);
    }

    let lookup_pair = |name: &str, owner: Option<&str>| -> (Option<Span>, Option<Span>) {
        // Check inline `#assert` / `#invariant` statements first if obligation mentions `assert`/`invariant`.
        let owner_key = owner
            .map(str::to_owned)
            .or_else(|| {
                let tail = name
                    .strip_prefix("spec::")
                    .or_else(|| name.strip_prefix("lemma::"))
                    .or_else(|| name.strip_prefix("law::"))
                    .or_else(|| name.strip_prefix("protocol::"))
                    .or_else(|| name.strip_prefix("inv::"))
                    .or_else(|| name.strip_prefix("lean::"))
                    .unwrap_or(name);
                tail.split("::").next().map(str::to_owned)
            })
            .unwrap_or_default();

        let inline_span = spec
            .fn_stmt_records
            .get(&owner_key)
            .and_then(|recs| {
                if name.contains("assert") {
                    recs.iter()
                        .find(|r| matches!(r.node, zil_syntax::formal::FormalStmtNode::Assert(_)))
                        .map(|r| r.span)
                } else if name.contains("invariant") {
                    recs.iter()
                        .find(|r| {
                            matches!(r.node, zil_syntax::formal::FormalStmtNode::Invariant(_))
                        })
                        .map(|r| r.span)
                } else {
                    None
                }
            });

        let clause_span = inline_span
            .or_else(|| clause_by_owner.get(&owner_key).copied())
            .or_else(|| {
                owner_key
                    .rsplit('.')
                    .next()
                    .and_then(|short| clause_by_owner.get(short).copied())
            });
        let prog_span = inline_span
            .or_else(|| fn_spans.get(&owner_key).copied())
            .or_else(|| {
                owner_key
                    .rsplit('.')
                    .next()
                    .and_then(|short| fn_spans.get(short).copied())
            });
        (clause_span, prog_span)
    };

    let mut pairs: Vec<(String, Option<Span>, Option<Span>)> = Vec::new();
    for ob in &ledger.obligations {
        let (c, p) = lookup_pair(&ob.name, None);
        if c.is_some() || p.is_some() {
            pairs.push((ob.name.clone(), c, p));
        }
    }
    for f in &ledger.failures {
        let (c, p) = lookup_pair(&f.obligation, f.owner.as_deref());
        if c.is_some() || p.is_some() {
            pairs.push((f.obligation.clone(), c, p));
        }
    }
    for (name, c, p) in pairs {
        ledger.record_spans(name, c, p);
    }
}
