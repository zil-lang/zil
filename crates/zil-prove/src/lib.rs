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
pub mod domain;
pub mod expr;
pub mod kernel;
pub mod lean_comparator;
pub mod ledger;
pub mod numeric_ops;
pub mod passive_ssa;
pub mod protocol;
pub mod release;
pub mod reuse;
pub mod smt;
pub mod spec_ir;
pub mod sym_exec;
pub mod unsafe_drop;
pub mod verify;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Instant;
use zil_base::Fingerprint;
use zil_check::VerifiedModule;
use zil_syntax::ast::{FormalItem, Module};

pub use classify::{ArithTrapSite, FnSemanticProfile, classify_module};
pub use domain::{
    DomainEnv, domain_env_for_models, domain_of_definition, int_width_from_type_name,
    is_trivially_true, param_range_domain, requires_domain_obligations,
};
pub use kernel::{
    KernelViolation, StateVersionTracker, check_k3_strict_positivity,
    check_model_recursion_legality, check_proof_kernel, check_proof_kernel_with_cache,
};
pub use lean_comparator::{
    ComparatorError, ExportedLeanTheorem, LeanProofReceipt, LeanStrictExport, export_lean_module,
    export_lean_module_for_strict, export_lean_module_with_width, lean_cache_key,
    live_lean_version, resolve_lean_binary, resolve_lean_timeout_ms, run_lean_verifier,
    run_lean_verifier_with_bin, run_lean_verifier_with_bin_and_cache,
    run_lean_verifier_with_bin_timeout_and_cancel, run_lean_verifier_with_cache,
    run_lean_verifier_with_policy_and_cache, run_lean_verifier_with_policy_cache_and_cancel,
    verify_lean_disk_receipt_live, verify_lean_receipt,
};
pub use ledger::{
    AxiomEntry, FailureKind, FailureRecord, ObligationEntry, ObligationStatus, ProofPolicy,
    ProofRecord, ProveMetrics, ProveVerdict, StabilityAssumption, TrustLedger,
    UnsafeObligationRecord, VerificationLevel,
};
pub use protocol::{
    DomainReadFootprint, ProtocolCheckOptions, check_domain_stability,
    extract_domain_read_footprint,
};
pub use release::{
    BlockVisibility, CandidateEvidence, CandidateReleaseView, CompatJustification, CompatVerdict,
    PublicContractSummary, RELEASE_BASELINE_SCHEMA_VERSION, ReleaseBaseline, ReleaseReconciliation,
    ReleaseViolationKind, RequiredObligation, achieved_policy_from_status,
    check_public_compatibility, evidence_satisfies_policy, parse_proof_policy,
    policy_strength_rank, prove_metrics_to_json, reconcile_release_set,
    reconcile_release_set_with_reviewed_baseline, render_prove_cli_json, verify_baseline_unchanged,
};
pub use reuse::{
    CachedProofArtifact, CrossProcessReplayCache, LemmaDepSummary, ObservedProofDep,
    ObservedProofGoal, OwnerDependencySlice, PROOF_CACHE_ABI_VERSION, PROOF_ENCODER_VERSION,
    PROOF_KERNEL_VERSION, PROOF_SEMANTIC_VERSION, ProofCacheKey, ProofGoalKey, ProofOrigin,
    ProofReuseCache, ProofReuseStats, ProofValueContext, ProofWireError, SessionProofCache,
    aggregate_unbounded_proved_goals, canonical_premise_fp, canonical_vc_fp,
    compute_fn_dependency_slice, compute_law_dependency_slice, compute_lean_dependency_slice,
    compute_lemma_dependency_slice, compute_protocol_dependency_slice, count_revoked_goals,
    decode_replayable_artifact, encode_replayable_artifact, expected_asserts_fp,
    fp_ir_fn_semantics_alpha_free, goal_result_fp, is_pure_inlinable_ir_fn,
    normalize_pointer_width, premise_cache_key, status_is_unbounded_proved,
};
pub use smt::{
    SatStatus, SmtSolver, SmtVc, VacuityStatus, VcResult, check_vc, check_vc_with_cache,
    check_vc_with_context, live_solver_version, smt_wrap_int, smt_wrap_int_for_width,
};
pub use spec_ir::{
    ObligationSpecMeta, SpecError, SpecModule, attach_ir_signatures, attach_ir_signatures_and_deps,
    check_spec_fidelity, check_spec_fidelity_with_source, collect_obligation_spec_meta,
    format_formal_expr, lower_spec_module, lower_spec_module_with_source,
    preregister_spec_obligations, spec_clause_key,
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
    pub pointer_width: u32,
    /// Optional v3 verification policy. When `Some`, overrides `level` and `strict`.
    pub policy: Option<ProofPolicy>,
    /// Optional cooperative cancellation token checked at pipeline & VC boundaries.
    pub cancellation: Option<zil_base::CancellationToken>,
}

impl ProveOptions {
    pub fn effective_policy(&self) -> ProofPolicy {
        self.policy
            .unwrap_or_else(|| ProofPolicy::from_level_and_strict(self.level, self.strict))
    }

    pub fn effective_level(&self) -> VerificationLevel {
        match self.policy {
            Some(p) => p.verification_level(),
            None => self.level,
        }
    }

    pub fn effective_strict(&self) -> bool {
        match self.policy {
            Some(p) => p.is_strict(),
            None => self.strict,
        }
    }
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
            pointer_width: 64,
            policy: None,
            cancellation: None,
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
    pub policy: ProofPolicy,
    pub profiles: Vec<FnSemanticProfile>,
    pub exported_lean: Vec<ExportedLeanTheorem>,
    pub trust_ledger: TrustLedger,
    pub metrics: ProveMetrics,
    pub reuse_stats: ProofReuseStats,
    pub observed_goals: Vec<ObservedProofGoal>,
    pub obligation_meta: BTreeMap<String, ObligationSpecMeta>,
}

impl ProvedModule {
    pub fn verdict(&self) -> ProveVerdict {
        self.trust_ledger.verdict(self.level, self.strict)
    }

    /// Fine-grained v3 verdict under `self.policy` (distinguishes `SpecError`, `Refuted`,
    /// `CandidateCounterexample`, `StrictLean`, `NoGoals`, `ProvedWithAssumptions`, etc.).
    pub fn policy_verdict(&self) -> ProveVerdict {
        self.trust_ledger.verdict_for_policy(self.policy)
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

    let eff_policy = opts.effective_policy();
    let eff_level = opts.effective_level();
    let eff_strict = opts.effective_strict();
    let is_cancelled = || {
        opts.cancellation
            .as_ref()
            .is_some_and(zil_base::CancellationToken::is_cancelled)
    };

    // 1b. Pre-register EVERY parsed formal obligation from SpecIR as `Unproved` BEFORE any
    //     verifier runs so NO formal clause or inline statement can ever be silently dropped!
    preregister_spec_obligations(&spec, &mut ledger);

    let mut auto_proof_lines = 0usize;
    let mut profiles = Vec::new();
    let mut exported_lean = Vec::new();

    if is_cancelled() {
        ledger.cancelled = true;
    } else {
        // 2. Minimal First-Class Proof Kernel (K1–K8) with incremental lemma/law reuse.
        let (_kernel_violations, lemma_summaries) = check_proof_kernel_with_cache(
            &spec,
            Some(verified),
            opts.solver,
            eff_strict,
            pw,
            &mut ledger,
            cache,
            &mut reuse_stats,
            &mut observed_goals,
        );

        if is_cancelled() {
            ledger.cancelled = true;
        } else {
            // 3. THE ONE Unified Body-IR Symbolic Execution Engine (R1–R10):
            //    verifies ordinary `#spec` contracts, effect (`no_alloc`/`no_oom`), `no_trap` arithmetic,
            //    inline `#assert`/`#invariant`/`#proof`/`#ghost assert`, `#protocol` ghost state machines,
            //    `ensures_cancel` contributions, and type-qualified domain stability over ONE shared
            //    `SymbolicState`, ONE CFG executor, ONE Hoare loop inductor, and ONE typed expression encoder.
            let vopts = VerifyOptions {
                level: eff_level,
                bounded_steps: opts.bounded_steps,
                solver: opts.solver,
                strict: eff_strict,
                pointer_width: pw,
                cancellation: opts.cancellation.clone(),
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

            if is_cancelled() {
                ledger.cancelled = true;
            } else {
                // 5. Path-sensitive `unsafe` + `ghost linear` + `Drop` / call-site FFI verification (per-module AST lookup).
                unsafe_drop::verify_unsafe_and_drop_modules_with_cache(
                    verified,
                    &ast_modules,
                    &spec,
                    opts.solver,
                    eff_strict,
                    pw,
                    &lemma_summaries,
                    &mut ledger,
                    cache,
                    &mut reuse_stats,
                    &mut observed_goals,
                );
            }
        }
    }

    // 6. Level-4 Lean 4 export (if requested via `--export-lean DIR` or `--mode lean` / `StrictLean`)
    //    and real external `lean` execution (fail-closed if `lean` is absent, if 0 Lean theorems
    //    were exported for a module with formal specs, or if ANY root obligation is uncovered
    //    under `ProofPolicy::StrictLean`).
    if !ledger.cancelled {
        let explicit_lean_policy = matches!(
            opts.policy,
            Some(ProofPolicy::Lean | ProofPolicy::StrictLean)
        );
        let is_strict_lean = matches!(opts.policy, Some(ProofPolicy::StrictLean));
        let lean_out_dir = opts.export_lean_dir.clone().or_else(|| {
            if eff_level == VerificationLevel::Lean {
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
        let mut strict_skipped_roots: Vec<(String, String)> = Vec::new();
        exported_lean = if let Some(dir) = &lean_out_dir {
            if explicit_lean_policy {
                let illegal_models = if spec.models.is_empty()
                    && spec.trait_contracts.iter().all(|t| t.models.is_empty())
                    && spec.impl_bindings.iter().all(|b| b.models.is_empty())
                {
                    BTreeSet::new()
                } else {
                    check_model_recursion_legality(
                        &spec,
                        Some(verified.module()),
                        opts.solver,
                        eff_strict,
                        pw,
                    )
                    .0
                };
                match export_lean_module_for_strict(&spec, Some(verified), dir, pw, &illegal_models)
                {
                    Ok(strict_exp) => {
                        for (err_ob, reason) in strict_exp.spec_errors {
                            ledger.record_obligation(
                                err_ob.clone(),
                                "lean-export",
                                ObligationStatus::Failed,
                                reason.clone(),
                                None,
                            );
                            ledger.failures.push(FailureRecord {
                                obligation: err_ob.clone(),
                                owner: Some(module_name.to_owned()),
                                clause: Some(err_ob),
                                path_id: None,
                                phase: "lean-export".to_owned(),
                                kind: FailureKind::SpecOrInputError,
                                reason,
                                counterexample: None,
                            });
                        }
                        strict_skipped_roots = strict_exp.skipped_unsupported;
                        strict_exp.exported
                    }
                    Err(e) => {
                        let ob = format!("lean_export::{module_name}");
                        ledger.record_obligation(
                            ob.clone(),
                            "lean-export",
                            ObligationStatus::Failed,
                            e.clone(),
                            None,
                        );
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
                match export_lean_module_with_width(&spec, dir, pw) {
                    Ok(list) => list,
                    Err(e) => {
                        let ob = format!("lean_export::{module_name}");
                        ledger.record_obligation(
                            ob.clone(),
                            "lean-export",
                            ObligationStatus::Failed,
                            e.clone(),
                            None,
                        );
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
            }
        } else {
            Vec::new()
        };

        if eff_level == VerificationLevel::Lean {
            if exported_lean.is_empty() && (!explicit_lean_policy || !ledger.obligations.is_empty())
            {
                ledger.record_obligation(
                    format!("lean_coverage::{module_name}"),
                    "lean4-comparator",
                    ObligationStatus::Unsupported,
                    format!(
                        "L4 Lean external verification requested for `{module_name}`, but 0 Lean theorems were exported/verified"
                    ),
                    None,
                );
            }
            let lean_ver = live_lean_version();
            for thm in &exported_lean {
                if is_cancelled() {
                    ledger.cancelled = true;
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
                match run_lean_verifier_with_policy_cache_and_cancel(
                    thm,
                    None,
                    cache,
                    Some(&mut reuse_stats),
                    is_strict_lean,
                    opts.cancellation.as_ref(),
                ) {
                    Ok((_, rec)) => {
                        let origin = rec.origin;
                        let steps = rec.steps;
                        let detail = format!(
                            "verified by real `lean` execution on {}",
                            thm.file_path.display()
                        );
                        ledger.record_obligation(
                            rec.obligation.clone(),
                            "lean4-comparator",
                            ObligationStatus::ProvedLeanExternal,
                            detail.clone(),
                            None,
                        );
                        // Promote faithfully exported `model::*` legality obligations to
                        // `ProvedLeanExternal` once real `lean` typechecks & proves termination
                        // of the exported `#model` definitions (P0-4 + StrictLean).
                        if explicit_lean_policy && rec.proof_object_checked {
                            for mob in &thm.exported_model_obligations {
                                let has_model_failure = ledger.failures.iter().any(|f| {
                                    f.obligation == *mob
                                        || f.clause.as_deref() == Some(mob.as_str())
                                });
                                let already_failed = ledger.obligations.iter().any(|o| {
                                    o.name == *mob && o.status == ObligationStatus::Failed
                                });
                                if !has_model_failure
                                    && !already_failed
                                    && ledger.obligations.iter().any(|o| o.name == *mob)
                                {
                                    ledger.record_obligation(
                                        mob.clone(),
                                        "lean4-comparator",
                                        ObligationStatus::ProvedLeanExternal,
                                        detail.clone(),
                                        None,
                                    );
                                }
                            }
                        }
                        if explicit_lean_policy
                            && !thm.root_obligation.is_empty()
                            && ledger
                                .obligations
                                .iter()
                                .any(|o| o.name == thm.root_obligation)
                        {
                            let matches_root = |f: &FailureRecord| -> bool {
                                f.obligation == thm.root_obligation
                                    || f.clause.as_deref() == Some(thm.root_obligation.as_str())
                            };
                            let is_supersedable_smt_failure = |f: &FailureRecord| -> bool {
                                matches!(
                                    f.kind,
                                    FailureKind::SolverError
                                        | FailureKind::ProofCheckRejected
                                        | FailureKind::TruncatedOrUnknown
                                        | FailureKind::ToolUnavailable
                                ) && !matches!(
                                    f.phase.as_str(),
                                    "lean4-comparator"
                                        | "lean-export"
                                        | "model-wf"
                                        | "spec-lower"
                                        | "spec-fidelity"
                                        | "typed-logic-ir"
                                )
                            };
                            let has_blocking_failure = ledger
                                .failures
                                .iter()
                                .any(|f| matches_root(f) && !is_supersedable_smt_failure(f));
                            let has_supersedable_failure = ledger
                                .failures
                                .iter()
                                .any(|f| matches_root(f) && is_supersedable_smt_failure(f));

                            if is_strict_lean
                                && rec.proof_object_checked
                                && !has_blocking_failure
                                && has_supersedable_failure
                            {
                                let superseded_sub_obs: BTreeSet<String> = ledger
                                    .failures
                                    .iter()
                                    .filter(|f| matches_root(f) && is_supersedable_smt_failure(f))
                                    .map(|f| f.obligation.clone())
                                    .collect();
                                ledger.failures.retain(|f| {
                                    !(matches_root(f) && is_supersedable_smt_failure(f))
                                });
                                for ob in &mut ledger.obligations {
                                    if ob.name == thm.root_obligation {
                                        ob.phase = "lean4-comparator".to_owned();
                                        ob.status = ObligationStatus::ProvedLeanExternal;
                                        ob.detail = detail.clone();
                                        ob.counterexample = None;
                                    } else if superseded_sub_obs.contains(&ob.name) {
                                        ob.phase = "lean4-comparator".to_owned();
                                        ob.status = ObligationStatus::ProvedLeanExternal;
                                        ob.detail = format!(
                                            "superseded and discharged by Lean 4 verification of `{}`",
                                            thm.root_obligation
                                        );
                                        ob.counterexample = None;
                                    }
                                }
                            } else if !has_blocking_failure {
                                ledger.record_obligation(
                                    thm.root_obligation.clone(),
                                    "lean4-comparator",
                                    ObligationStatus::ProvedLeanExternal,
                                    detail,
                                    None,
                                );
                            }
                        }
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
                    Err(ComparatorError::Cancelled) => {
                        ledger.cancelled = true;
                        break;
                    }
                    Err(ComparatorError::Timeout { timeout_ms, detail }) => {
                        let ob = format!("lean::{}", thm.name);
                        let msg = format!(
                            "[Lean Comparator Check 4] external Lean checker timed out after {timeout_ms}ms: {detail}"
                        );
                        ledger.record_obligation(
                            ob.clone(),
                            "lean4-comparator",
                            ObligationStatus::Unknown,
                            msg.clone(),
                            None,
                        );
                        ledger.failures.push(FailureRecord {
                            obligation: ob.clone(),
                            owner: Some(thm.name.clone()),
                            clause: Some(ob),
                            path_id: None,
                            phase: "lean4-comparator".to_owned(),
                            kind: FailureKind::TruncatedOrUnknown,
                            reason: msg,
                            counterexample: None,
                        });
                        observed_goals.push(ObservedProofGoal {
                            owner_def: lean_slice.owner_def,
                            goal_key: lean_goal,
                            contract_fp: lean_slice.contract_fp,
                            result_fp: goal_result_fp(ObligationStatus::Unknown, false, 0),
                            dependency_slice_fp: lean_slice.dependency_slice_fp,
                            deps: lean_slice.deps,
                            status: ObligationStatus::Unknown,
                            origin: ProofOrigin::Uncovered,
                        });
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
                        observed_goals.push(ObservedProofGoal {
                            owner_def: lean_slice.owner_def,
                            goal_key: lean_goal,
                            contract_fp: lean_slice.contract_fp,
                            result_fp: goal_result_fp(ObligationStatus::Unsupported, false, 0),
                            dependency_slice_fp: lean_slice.dependency_slice_fp,
                            deps: lean_slice.deps,
                            status: ObligationStatus::Unsupported,
                            origin: ProofOrigin::Uncovered,
                        });
                    }
                    Err(err) => {
                        let kind = match &err {
                            ComparatorError::LeanBinaryNotFound { .. } => {
                                FailureKind::ToolUnavailable
                            }
                            ComparatorError::Timeout { .. } => FailureKind::TruncatedOrUnknown,
                            ComparatorError::NonZeroExit { .. } => FailureKind::SolverError,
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

            // Upgrade per-path SMT sub-obligations (`no_trap::<target>::*`, `<target>::spec_ensures*`)
            // ONLY when ALL corresponding parent `#spec` root obligations for `<target>` were
            // genuinely verified as `ProvedLeanExternal` (never overwriting `Failed`!).
            if explicit_lean_policy {
                let mut no_trap_all_lean: std::collections::BTreeMap<String, bool> =
                    std::collections::BTreeMap::new();
                let mut ensures_all_lean: std::collections::BTreeMap<String, bool> =
                    std::collections::BTreeMap::new();
                for o in &ledger.obligations {
                    if let Some(rest) = o.name.strip_prefix("spec_clause::")
                        && let Some((target_part, tail)) = rest.split_once("::")
                    {
                        let is_lean = o.status == ObligationStatus::ProvedLeanExternal;
                        if tail == "no_trap" || tail.ends_with("::no_trap") {
                            let entry = no_trap_all_lean
                                .entry(target_part.to_owned())
                                .or_insert(true);
                            *entry &= is_lean;
                        } else if tail.starts_with("ensures_") || tail.contains("::ensures_") {
                            let entry = ensures_all_lean
                                .entry(target_part.to_owned())
                                .or_insert(true);
                            *entry &= is_lean;
                        }
                    }
                }
                let mut to_upgrade: Vec<String> = Vec::new();
                for o in &ledger.obligations {
                    if matches!(
                        o.status,
                        ObligationStatus::Failed
                            | ObligationStatus::ProvedLeanExternal
                            | ObligationStatus::TrustedAxiom
                    ) {
                        continue;
                    }
                    if let Some(rest) = o.name.strip_prefix("no_trap::")
                        && let Some((target_part, _)) = rest.split_once("::")
                        && no_trap_all_lean.get(target_part) == Some(&true)
                    {
                        to_upgrade.push(o.name.clone());
                    } else if let Some((target_part, tail)) = o.name.split_once("::")
                        && (tail == "spec_ensures" || tail.starts_with("spec_ensures_"))
                        && ensures_all_lean.get(target_part) == Some(&true)
                    {
                        to_upgrade.push(o.name.clone());
                    }
                }
                for ob_name in to_upgrade {
                    ledger.record_obligation(
                        ob_name,
                        "lean4-comparator",
                        ObligationStatus::ProvedLeanExternal,
                        "discharged by Lean 4 verification of parent `#spec` root obligation",
                        None,
                    );
                }
            }

            // Under `ProofPolicy::StrictLean`, EVERY non-axiom root obligation MUST be verified
            // by Lean 4 (never letting 1 true `#lemma` mask an SMT-only or unsupported `#spec`!).
            if is_strict_lean {
                let mut uncovered: Vec<(String, String)> = Vec::new();
                for (root_ob, reason) in strict_skipped_roots {
                    let already_failed = ledger
                        .obligations
                        .iter()
                        .any(|o| o.name == root_ob && o.status == ObligationStatus::Failed);
                    if !already_failed {
                        uncovered.push((
                            format!("lean_coverage::{root_ob}"),
                            format!(
                                "StrictLean coverage incomplete: root `{root_ob}` not exported to Lean 4 ({reason})"
                            ),
                        ));
                    }
                }
                for o in &ledger.obligations {
                    if o.name.starts_with("lean_coverage::")
                        || o.name.starts_with("lean::")
                        || matches!(
                            o.status,
                            ObligationStatus::ProvedLeanExternal
                                | ObligationStatus::Failed
                                | ObligationStatus::TrustedAxiom
                        )
                    {
                        continue;
                    }
                    let cov_name = format!("lean_coverage::{}", o.name);
                    if !uncovered.iter().any(|(n, _)| n == &cov_name) {
                        uncovered.push((
                            cov_name,
                            format!(
                                "StrictLean coverage incomplete: root `{}` ended with `{:?}` instead of `ProvedLeanExternal`",
                                o.name, o.status
                            ),
                        ));
                    }
                }
                for (cov_name, detail) in uncovered {
                    ledger.record_obligation(
                        cov_name,
                        "lean4-comparator",
                        ObligationStatus::Unsupported,
                        detail,
                        None,
                    );
                }
            }
        }
    }

    // 6b. Record `vc_uncovered` for every obligation ending in Unproved/Unsupported/Unknown/Truncated
    //     and compute `revoked_obligations` against any prior session goal snapshot.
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

    if let Some(c) = cache
        && !ledger.cancelled
    {
        if let Some(prev_proved) = c.get_module_goals(module_name) {
            reuse_stats.revoked_obligations += count_revoked_goals(&prev_proved, &observed_goals);
        }
        let currently_proved = aggregate_unbounded_proved_goals(&observed_goals);
        c.put_module_goals(module_name, currently_proved);
    }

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
    let unproved_obligations = ledger.incomplete_or_failed_count(eff_strict);
    let metrics = ProveMetrics {
        program_loc,
        spec_loc: spec.spec_loc,
        manual_proof_loc: spec.manual_proof_loc,
        auto_generated_proof_loc: generated_smt_lines + exported_lean_lines,
        generated_vc_count: vc_metrics.generated_vc_count,
        generated_smt_lines,
        exported_lean_lines,
        alethe_proof_steps,
        alethe_certificate_bytes: vc_metrics.alethe_certificate_bytes,
        alethe_replay_ms: vc_metrics.alethe_replay_ms,
        kernel_proof_steps,
        // Never hardcode `0usize` at runtime: adapter-free verifier invariants are
        // verified by explicit static source audits instead of a runtime constant.
        verifier_adapter_loc: None,
        unproved_obligations,
        trusted_axioms: ledger.axioms.len(),
        prove_ms: start.elapsed().as_millis() as u64,
    };

    let mut obligation_meta = collect_obligation_spec_meta(&spec);
    attach_ir_signatures_and_deps(&mut obligation_meta, verified.module(), &spec);

    ProvedModule {
        module_name: module_name.to_owned(),
        level: eff_level,
        strict: eff_strict,
        policy: eff_policy,
        profiles,
        exported_lean,
        trust_ledger: ledger,
        metrics,
        reuse_stats,
        observed_goals,
        obligation_meta,
    }
}
