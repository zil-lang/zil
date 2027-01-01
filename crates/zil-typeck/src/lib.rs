//! typeck: Source AST to a monomorphic body IR module.
//!
//! Contract: `spec/source-lowering.md`. The layers are resolve/collect
//! ([`items`]), infer ([`infer`], producing [`thir`]) and mono/build
//! ([`build`]). typeck decides names, types and structure only; it grants no
//! safety admission. Every function it produces is checked by the semantic
//! kernel through `zil-solve`/`zil-check`.
#![forbid(unsafe_code)]
#![deny(clippy::wildcard_enum_match_arm)]

mod build;
mod diag;
mod domain_borrow_deps;
mod drop_elab;
mod effective_sig;
mod incremental;
mod incremental_coherence;
mod infer;
mod items;
mod literal;
pub mod observed;
#[cfg(feature = "ide")]
pub mod semantic_completion;
#[cfg(feature = "ide")]
pub mod semantic_index;
mod suspend_summary;
mod thir;
mod ty;
mod ty_fmt;

pub use build::Limits;
pub mod formal_interface;
pub use effective_sig::{
    EffectiveAdtSig, EffectiveCallableBound, EffectiveCallableKind, EffectiveCallbackBound,
    EffectiveDomainBorrowDep, EffectiveFnSig, EffectiveGenericBound, EffectiveModuleSignature,
    EffectiveReceiverContract, EffectiveScopePerm, EffectiveSigBreak, EffectiveSuspendCondition,
    EffectiveTraitSig, ResolvedDeclSig, Variance, check_effective_sig_compat,
    extract_effective_signature,
};
pub use formal_interface::{
    ExternalAssumption, ExternalAssumptionKind, FormalFnSummary, FormalModuleInterface,
    FormalProofBackend, FormalProofEntry, FormalSpecEntry, FormalVerificationReport,
    FormalVerifyMode, ModifiableRange, ObligationOutcome, ProofStatus, TrustObligation,
    TrustObligationKind, UnavailableProofBackend, UnverifiedReason, extract_formal_interface,
    verify_formal_interface,
};
pub use incremental::{
    IncrementalBaseline, ModuleDepRecord, ModuleExportFpCache, ProgramSuspendSummaries,
    compute_module_dep_records, compute_module_dep_records_cached,
    compute_module_dep_records_with_coherence,
    compute_module_dep_records_with_coherence_and_suspend, compute_reusable_modules,
    module_export_signature_fp,
};
pub use observed::{
    BodyEffectSummary, FnObservedDeps, FnObservedRecord, ModuleObservedRecord, ObservedBaseline,
    ObservedContext, ResolvedFnDep, TopFnSyntaxRecord,
};

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use zil_base::{Diagnostic, FileId, ModuleId, SourceUnit, Span};
use zil_ir::body::{FloatTy, FnId, FunctionCertificate, IntTy, Module, SourceMap};
use zil_syntax::ast;

/// A compile-time value returned by a host [`ConstEvaluator`].
/// Types are carried by the receiving expression in the caller's module,
/// so `CtValue` never mixes `TyId`s across modules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CtValue {
    Unit,
    Bool(bool),
    Int {
        ty: IntTy,
        bits: u128,
    },
    Float {
        ty: FloatTy,
        bits: u64,
    },
    Aggregate {
        variant: Option<u32>,
        fields: Vec<CtValue>,
    },
    ErrorUnion {
        ok: bool,
        payload: Box<CtValue>,
    },
}

/// Host-injected compile-time evaluator (`spec/source-lowering.md` §1, A2).
/// `zil-typeck` lowers `#(expr)` to a self-contained closed body IR module
/// and delegates verification + execution (`zil-solve` -> `zil-check` ->
/// `zil-interp`) to the host.
pub trait ConstEvaluator {
    #[allow(clippy::result_large_err)]
    fn eval(&mut self, module: Module, entry: FnId, span: Span) -> Result<CtValue, Diagnostic>;
}

/// Granular accounting for incremental root reuse and monomorphic instance lowering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IncrementalReuseStats {
    /// Non-generic root functions in reusable modules eligible for incremental remapping.
    pub eligible_roots: usize,
    /// Eligible root functions that had a unique candidate body and source map in the baseline.
    pub candidate_roots: usize,
    /// Candidate root functions committed into the new module via transactional remapping.
    pub committed_roots: usize,
    /// Functions whose THIR had to be lazily re-inferred on demand during monomorphization.
    pub reinferred_roots: usize,
    /// Monomorphic function/closure instances newly lowered from THIR in this build.
    pub rebuilt_instances: usize,
    /// Function instances populated via transactional IR remapping.
    pub remapped_instances: usize,
    /// Queued instances that lacked THIR or failed to emit a body/source map.
    pub missing_maps: usize,
}

/// The lowered program: candidate IR plus its source evidence.
#[derive(Debug)]
pub struct Lowered {
    pub module: Module,
    pub source_map: SourceMap,
    /// Entry roots (every non-generic normal function) by source name.
    pub roots: Vec<(String, FnId)>,
    /// Number of non-generic root functions reused directly from an incremental baseline.
    pub reused_fns: usize,
    /// Total number of non-generic root functions in this program.
    pub total_root_fns: usize,
    /// Pre-remapped untrusted candidate [`FunctionCertificate`]s indexed by `FnId.index()`
    /// for functions reused from an incremental baseline.
    pub reused_certs: Vec<Option<FunctionCertificate>>,
    /// Number of generic or scope-parameterized instantiation requests that reused
    /// an already-compiled shared canonical instance.
    pub mono_shared_hits: usize,
    /// Number of distinct generic or scope-parameterized function instances emitted.
    pub mono_distinct_instances: usize,
    /// Exact number of `infer::infer_fn` executions performed during this lowering pass.
    pub inferred_fns: usize,
    /// Detailed root vs instance incremental reuse telemetry.
    pub incremental_stats: IncrementalReuseStats,
    /// Optional function-level observed-dependency baseline captured when
    /// resident or `--semantic-cache` incremental tracking is active.
    pub observed_baseline: Option<ObservedBaseline>,
}

/// One explicit driver-resolved import edge for a [`ModuleInput`] or
/// [`semantic_index::SemanticModuleInput`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedImportEdge {
    /// Local binding alias in the importing module (`imp.alias` or `imp.path.last()`).
    pub alias: String,
    /// Exact written import path joined by `.` (e.g. `"detail"`, `"base.lib"`).
    pub written_path: String,
    /// Target module index inside the `modules` slice.
    pub target: usize,
}

/// One parsed source module in a multi-module program.
pub struct ModuleInput<'a> {
    /// Canonical dot-separated module path (e.g. `"a.detail"`, `"base"`, `"std.store"`).
    /// Empty string for the compilation root module.
    pub path: String,
    pub ast: &'a ast::Module,
    /// Explicit driver-resolved imports for this module.
    /// When `Some(edges)`, `zil-typeck` resolves AST `import` declarations strictly
    /// through `edges` (never guessing via global `mod_by_path`).
    /// When `None`, falls back to `imp.path.join(".")` lookup in `mod_by_path`
    /// for standalone unit tests that construct `ModuleInput` directly.
    pub resolved_imports: Option<&'a [ResolvedImportEdge]>,
}

impl<'a> ModuleInput<'a> {
    pub fn new(path: impl Into<String>, ast: &'a ast::Module) -> Self {
        Self {
            path: path.into(),
            ast,
            resolved_imports: None,
        }
    }

    /// Resolves an AST `import` item to its target module index in `modules`.
    pub(crate) fn resolve_import_target(
        &self,
        imp: &ast::Import,
        path_to_mod: &std::collections::HashMap<&str, usize>,
    ) -> Option<usize> {
        let alias = imp
            .alias
            .as_deref()
            .or_else(|| imp.path.last().map(String::as_str))
            .unwrap_or("");
        let written = imp.path.join(".");
        if let Some(edges) = self.resolved_imports {
            edges
                .iter()
                .find(|e| e.alias == alias && e.written_path == written)
                .map(|e| e.target)
        } else {
            path_to_mod.get(written.as_str()).copied()
        }
    }
}

/// Lowers one parsed module without a compile-time evaluator.
pub fn lower_module(module: &ast::Module, limits: Limits) -> Result<Lowered, Vec<Diagnostic>> {
    lower_module_with_ct(module, limits, None)
}

/// Lowers one parsed module, delegating `#(...)` expressions to `ct`.
pub fn lower_module_with_ct(
    module: &ast::Module,
    limits: Limits,
    ct: Option<&mut dyn ConstEvaluator>,
) -> Result<Lowered, Vec<Diagnostic>> {
    lower_program(
        &[ModuleInput {
            path: String::new(),
            ast: module,
            resolved_imports: None,
        }],
        limits,
        ct,
    )
}

/// Lowers a multi-module program into a single monomorphic body IR module.
pub fn lower_program(
    modules: &[ModuleInput<'_>],
    limits: Limits,
    ct: Option<&mut dyn ConstEvaluator>,
) -> Result<Lowered, Vec<Diagnostic>> {
    lower_program_incremental(modules, limits, ct, None)
}

/// Lowers a multi-module program, optionally reusing verified function bodies and
/// source maps from `baseline` for modules whose source text and transitive
/// imported export signatures are unchanged.
pub fn lower_program_incremental(
    modules: &[ModuleInput<'_>],
    limits: Limits,
    ct: Option<&mut dyn ConstEvaluator>,
    baseline: Option<IncrementalBaseline<'_>>,
) -> Result<Lowered, Vec<Diagnostic>> {
    lower_program_with_observed(modules, limits, ct, baseline, None)
}

/// Lowers a multi-module program with optional function-level observed-dependency
/// tracking, two-phase dirty-producer early cutoff, and fail-closed span remapping.
pub fn lower_program_with_observed(
    modules: &[ModuleInput<'_>],
    limits: Limits,
    ct: Option<&mut dyn ConstEvaluator>,
    baseline: Option<IncrementalBaseline<'_>>,
    observed: Option<ObservedContext<'_>>,
) -> Result<Lowered, Vec<Diagnostic>> {
    lower_program_with_observed_and_cancel(modules, limits, ct, baseline, observed, None)
}

#[inline]
fn check_typeck_cancel(
    cancel: Option<&zil_base::CancellationToken>,
) -> Result<(), Vec<Diagnostic>> {
    if let Some(tok) = cancel {
        tok.check(zil_base::Phase::Types).map_err(|d| vec![d])
    } else {
        Ok(())
    }
}

/// Optional E7.4/E7.6 frontend semantic-index capture used exclusively by `diagnose`
/// to share already-computed item collection and incremental type inference with
/// same-version semantic queries. Ordinary compilation paths (`check`/`build`/`prove`)
/// never pass this.
#[cfg(feature = "ide")]
pub struct SemanticCaptureInput<'a> {
    pub modules: &'a [semantic_index::SemanticModuleInput<'a>],
    pub prev_index: Option<&'a semantic_index::SemanticIndex>,
    pub out: &'a mut Option<Arc<semantic_index::SemanticIndex>>,
    /// Set to `true` when incremental observed lowering proves that returned
    /// type-inference diagnostics are exact (no comptime/opaque-return dependency
    /// on skipped functions, all dirty functions inferred), allowing `diagnose`
    /// to skip redundant full-program non-incremental re-lowering.
    pub exact_incremental_error: Option<&'a mut bool>,
    /// Optional callback invoked immediately when a clean `SemanticIndex` is
    /// captured (prior to IR lowering / monomorphization / verification) so
    /// `diagnose_with_snapshot_hook` can publish an early immutable snapshot.
    pub on_early_index: Option<&'a mut dyn FnMut(Arc<semantic_index::SemanticIndex>)>,
}

#[cfg(feature = "ide")]
fn diags_are_recoverable_type_errors(diags: &[Diagnostic]) -> bool {
    !diags.is_empty()
        && diags.iter().all(|d| {
            !matches!(
                d.category,
                zil_base::ResultCategory::Cancelled
                    | zil_base::ResultCategory::ResourceLimit
                    | zil_base::ResultCategory::InfraError
            )
        })
}

#[cfg(feature = "ide")]
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn capture_semantic_index<'a>(
    capture: SemanticCaptureInput<'_>,
    modules: &[ModuleInput<'_>],
    items: &items::Items<'a>,
    types: &mut ty::Types,
    thir: &[Option<Rc<thir::ThirFn>>],
    reused_roots: Option<&[bool]>,
    limits: Limits,
    cancel: Option<&zil_base::CancellationToken>,
    precomputed_sigs_fp: Option<zil_base::Fingerprint>,
) -> Result<usize, Vec<Diagnostic>> {
    // When formal/ghost items were stripped, pass the exact stripped ASTs that
    // `items` borrows so `IndexBuilder` matches `Items` one-to-one.
    let cap_inputs: Vec<semantic_index::SemanticModuleInput<'_>> = capture
        .modules
        .iter()
        .zip(modules.iter())
        .map(|(cm, m)| semantic_index::SemanticModuleInput {
            path: cm.path.clone(),
            file_id: cm.file_id,
            text: cm.text,
            ast: m.ast,
            name_spans: cm.name_spans,
            resolved_imports: m.resolved_imports,
        })
        .collect();
    let validate_budget = capture.on_early_index.is_some();
    match semantic_index::build_semantic_index_from_parts(
        &cap_inputs,
        items,
        types,
        thir,
        reused_roots,
        capture.prev_index,
        limits,
        cancel,
        validate_budget,
        precomputed_sigs_fp,
    ) {
        Ok(Some((idx, extra_inferred))) => {
            let idx = Arc::new(idx);
            *capture.out = Some(Arc::clone(&idx));
            if let Some(hook) = capture.on_early_index {
                hook(idx);
            }
            Ok(extra_inferred)
        }
        Ok(None) => Ok(0),
        Err(_) => {
            check_typeck_cancel(cancel)?;
            Ok(0)
        }
    }
}

#[cfg(feature = "ide")]
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn capture_partial_semantic_index<'a>(
    capture: SemanticCaptureInput<'_>,
    modules: &[ModuleInput<'_>],
    items: &items::Items<'a>,
    types: &mut ty::Types,
    thir: &[Option<Rc<thir::ThirFn>>],
    reused_roots: Option<&[bool]>,
    partial_diags: &[Diagnostic],
    limits: Limits,
    cancel: Option<&zil_base::CancellationToken>,
    precomputed_sigs_fp: Option<zil_base::Fingerprint>,
) -> Result<(), Vec<Diagnostic>> {
    let cap_inputs: Vec<semantic_index::SemanticModuleInput<'_>> = capture
        .modules
        .iter()
        .zip(modules.iter())
        .map(|(cm, m)| semantic_index::SemanticModuleInput {
            path: cm.path.clone(),
            file_id: cm.file_id,
            text: cm.text,
            ast: m.ast,
            name_spans: cm.name_spans,
            resolved_imports: m.resolved_imports,
        })
        .collect();
    match semantic_index::build_partial_semantic_index_from_parts(
        &cap_inputs,
        items,
        types,
        thir,
        reused_roots,
        capture.prev_index,
        partial_diags,
        limits,
        cancel,
        precomputed_sigs_fp,
    ) {
        Ok(Some((idx, _))) => {
            *capture.out = Some(Arc::new(idx));
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(_) => {
            check_typeck_cancel(cancel)?;
            Ok(())
        }
    }
}

#[cfg(feature = "ide")]
struct PrePhaseAOutcome {
    early_extra_inferred: usize,
    precomputed_sigs_fp: Option<zil_base::Fingerprint>,
    any_comptime: bool,
    any_opaque_return: bool,
}

#[cfg(feature = "ide")]
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn run_pre_phase_a_for_semantic_capture_cold<'a>(
    modules: &[ModuleInput<'_>],
    items: &items::Items<'a>,
    types: &mut ty::Types,
    is_ct_flags: &[bool],
    curr_obs: &observed::CurrentObservedProgram,
    plan: &observed::ObservedPlan,
    thir: &mut [Option<Rc<thir::ThirFn>>],
    attempted_infer: &mut [bool],
    diags: &mut Vec<Diagnostic>,
    ct: &mut Option<&mut dyn ConstEvaluator>,
    limits: Limits,
    cancel: Option<&zil_base::CancellationToken>,
    semantic_capture: &mut Option<SemanticCaptureInput<'_>>,
) -> Result<PrePhaseAOutcome, Vec<Diagnostic>> {
    let fn_count = items.fns.len();
    let mut empty_ct_thir: [Option<Rc<thir::ThirFn>>; 0] = [];
    for i in 0..fn_count {
        if is_ct_flags[i] {
            check_typeck_cancel(cancel)?;
            attempted_infer[i] = true;
            thir[i] = infer::infer_fn(
                items,
                types,
                diags,
                &mut empty_ct_thir,
                None,
                limits,
                thir::FnRef(i as u32),
            )
            .map(Rc::new);
        }
    }
    if !diags.is_empty() {
        return Err(std::mem::take(diags));
    }

    let any_comptime = curr_obs.modules.values().any(|m| m.has_comptime);
    let any_opaque_return = items.fns.iter().any(|f| f.opaque_return_bounds.is_some());

    for &i in &plan.dirty_generic_fns {
        if !is_ct_flags[i] && !attempted_infer[i] && thir[i].is_none() {
            check_typeck_cancel(cancel)?;
            attempted_infer[i] = true;
            let ct_ref: Option<&mut dyn ConstEvaluator> = match ct {
                Some(c) => Some(&mut **c),
                None => None,
            };
            thir[i] = infer::infer_fn(
                items,
                types,
                diags,
                thir,
                ct_ref,
                limits,
                thir::FnRef(i as u32),
            )
            .map(Rc::new);
        }
    }
    for i in 0..fn_count {
        if !is_ct_flags[i]
            && items.fns[i].generics.is_empty()
            && !attempted_infer[i]
            && thir[i].is_none()
            && matches!(plan.status[i], observed::FnReuseStatus::Dirty)
        {
            check_typeck_cancel(cancel)?;
            attempted_infer[i] = true;
            let ct_ref: Option<&mut dyn ConstEvaluator> = match ct {
                Some(c) => Some(&mut **c),
                None => None,
            };
            thir[i] = infer::infer_fn(
                items,
                types,
                diags,
                thir,
                ct_ref,
                limits,
                thir::FnRef(i as u32),
            )
            .map(Rc::new);
        }
    }

    let mut precomputed_sigs_fp = None;
    let need_sigs_check = !any_comptime
        && !any_opaque_return
        && ((!diags.is_empty() && diags_are_recoverable_type_errors(diags))
            || (diags.is_empty()
                && semantic_capture
                    .as_ref()
                    .is_some_and(|cap| cap.on_early_index.is_some())));
    let sigs_unchanged = if need_sigs_check
        && let Some(cap) = semantic_capture.as_ref()
        && let Some(prev) = cap.prev_index
    {
        let cap_inputs: Vec<semantic_index::SemanticModuleInput<'_>> = cap
            .modules
            .iter()
            .zip(modules.iter())
            .map(|(cm, m)| semantic_index::SemanticModuleInput {
                path: cm.path.clone(),
                file_id: cm.file_id,
                text: cm.text,
                ast: m.ast,
                name_spans: cm.name_spans,
                resolved_imports: m.resolved_imports,
            })
            .collect();
        let (matched, fp) =
            semantic_index::program_sigs_match(&cap_inputs, items, is_ct_flags, prev);
        precomputed_sigs_fp = Some(fp);
        matched
    } else {
        false
    };

    if !diags.is_empty() {
        if !any_comptime
            && !any_opaque_return
            && sigs_unchanged
            && diags_are_recoverable_type_errors(diags)
            && let Some(mut capture) = semantic_capture.take()
            && let Some(exact_flag) = capture.exact_incremental_error.take()
        {
            check_typeck_cancel(cancel)?;
            *exact_flag = true;
            capture_partial_semantic_index(
                capture,
                modules,
                items,
                types,
                thir,
                None,
                diags,
                limits,
                cancel,
                precomputed_sigs_fp,
            )?;
        }
        return Err(std::mem::take(diags));
    }

    let mut early_extra_inferred = 0usize;
    if !any_comptime
        && !any_opaque_return
        && sigs_unchanged
        && semantic_capture
            .as_ref()
            .is_some_and(|cap| cap.on_early_index.is_some())
        && let Some(capture) = semantic_capture.take()
    {
        early_extra_inferred = capture_semantic_index(
            capture,
            modules,
            items,
            types,
            thir,
            None,
            limits,
            cancel,
            precomputed_sigs_fp,
        )?;
    }

    Ok(PrePhaseAOutcome {
        early_extra_inferred,
        precomputed_sigs_fp,
        any_comptime,
        any_opaque_return,
    })
}

#[cfg(feature = "ide")]
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn capture_wave_partial_error_cold<'a>(
    modules: &[ModuleInput<'_>],
    items: &items::Items<'a>,
    types: &mut ty::Types,
    is_ct_flags: &[bool],
    plan: &observed::ObservedPlan,
    thir: &mut [Option<Rc<thir::ThirFn>>],
    attempted_infer: &mut [bool],
    clean_closure_demoted: &[bool],
    reused: &[bool],
    diags: &mut Vec<Diagnostic>,
    ct: &mut Option<&mut dyn ConstEvaluator>,
    limits: Limits,
    cancel: Option<&zil_base::CancellationToken>,
    precomputed_sigs_fp: Option<zil_base::Fingerprint>,
    mut capture: SemanticCaptureInput<'_>,
) -> Result<(), Vec<Diagnostic>> {
    let Some(exact_flag) = capture.exact_incremental_error.take() else {
        return Ok(());
    };
    let fn_count = items.fns.len();
    for j in 0..fn_count {
        if !is_ct_flags[j]
            && items.fns[j].generics.is_empty()
            && !attempted_infer[j]
            && !clean_closure_demoted[j]
            && thir[j].is_none()
            && matches!(plan.status[j], observed::FnReuseStatus::Dirty)
        {
            check_typeck_cancel(cancel)?;
            attempted_infer[j] = true;
            let ct_ref: Option<&mut dyn ConstEvaluator> = match ct {
                Some(c) => Some(&mut **c),
                None => None,
            };
            thir[j] = infer::infer_fn(
                items,
                types,
                diags,
                thir,
                ct_ref,
                limits,
                thir::FnRef(j as u32),
            )
            .map(Rc::new);
        }
    }
    check_typeck_cancel(cancel)?;
    if diags_are_recoverable_type_errors(diags) {
        *exact_flag = true;
        capture_partial_semantic_index(
            capture,
            modules,
            items,
            types,
            thir,
            Some(reused),
            diags,
            limits,
            cancel,
            precomputed_sigs_fp,
        )?;
    }
    Ok(())
}

/// Cancellation-aware variant of [`lower_program_with_observed`].
pub fn lower_program_with_observed_and_cancel(
    modules: &[ModuleInput<'_>],
    limits: Limits,
    ct: Option<&mut dyn ConstEvaluator>,
    baseline: Option<IncrementalBaseline<'_>>,
    observed: Option<ObservedContext<'_>>,
    cancel: Option<&zil_base::CancellationToken>,
) -> Result<Lowered, Vec<Diagnostic>> {
    lower_program_inner(
        modules,
        limits,
        ct,
        baseline,
        observed,
        cancel,
        #[cfg(feature = "ide")]
        None,
    )
}

/// Variant of [`lower_program_with_observed_and_cancel`] that optionally builds or
/// incrementally updates a [`semantic_index::SemanticIndex`] directly from the
/// inferred `(Items, Types, ThirFn)` without repeating item collection or type
/// inference (E7.4 / E7.6).
#[cfg(feature = "ide")]
pub fn lower_program_with_semantic_capture(
    modules: &[ModuleInput<'_>],
    limits: Limits,
    ct: Option<&mut dyn ConstEvaluator>,
    baseline: Option<IncrementalBaseline<'_>>,
    observed: Option<ObservedContext<'_>>,
    cancel: Option<&zil_base::CancellationToken>,
    semantic_capture: Option<SemanticCaptureInput<'_>>,
) -> Result<Lowered, Vec<Diagnostic>> {
    lower_program_inner(
        modules,
        limits,
        ct,
        baseline,
        observed,
        cancel,
        semantic_capture,
    )
}

fn lower_program_inner(
    modules: &[ModuleInput<'_>],
    limits: Limits,
    ct: Option<&mut dyn ConstEvaluator>,
    baseline: Option<IncrementalBaseline<'_>>,
    mut observed: Option<ObservedContext<'_>>,
    cancel: Option<&zil_base::CancellationToken>,
    #[cfg(feature = "ide")] semantic_capture: Option<SemanticCaptureInput<'_>>,
) -> Result<Lowered, Vec<Diagnostic>> {
    check_typeck_cancel(cancel)?;
    let any_formal = modules.iter().any(|m| m.ast.has_formal_or_ghost);
    let owned_stripped: Vec<Option<ast::Module>>;
    let stripped_inputs: Vec<ModuleInput<'_>>;
    let modules: &[ModuleInput<'_>] = if any_formal {
        // `ModuleSuspendSummary` is keyed by `*const ast::Function`; stripping
        // formal/ghost items allocates fresh `ast::Module` nodes, so discard any
        // precomputed summaries built on unstripped AST pointers.
        if let Some(ref mut ctx) = observed {
            ctx.suspend_summaries = None;
        }
        owned_stripped = modules
            .iter()
            .map(|m| {
                m.ast
                    .has_formal_or_ghost
                    .then(|| zil_syntax::strip_formal_and_ghost(m.ast))
            })
            .collect();
        stripped_inputs = modules
            .iter()
            .zip(&owned_stripped)
            .map(|(m, ast)| ModuleInput {
                path: m.path.clone(),
                ast: ast.as_ref().unwrap_or(m.ast),
                resolved_imports: m.resolved_imports,
            })
            .collect();
        &stripped_inputs
    } else {
        modules
    };
    let mut types = ty::Types::default();
    let mut diags = Vec::new();
    let items = items::collect_program(modules, &mut types, &mut diags);
    if !diags.is_empty() {
        return Err(diags);
    }
    check_typeck_cancel(cancel)?;

    let is_ct_type_fn = |f: &items::FnDecl<'_>, types: &ty::Types| -> bool {
        matches!(types.data(f.result), ty::TyData::Type)
            || f.params
                .iter()
                .any(|p| matches!(types.data(p.ty), ty::TyData::Type))
    };
    let is_ct_flags: Vec<bool> = items.fns.iter().map(|f| is_ct_type_fn(f, &types)).collect();

    // Fast path 1: function-level observed-dependency early-cutoff + span remapping.
    if let Some(base) = baseline {
        if let Some(obs_ctx) = observed.as_ref()
            && let Some(prev_obs) = obs_ctx.prev
        {
            return lower_program_with_observed_baseline(
                modules,
                items,
                types,
                is_ct_flags,
                limits,
                ct,
                base,
                obs_ctx,
                prev_obs,
                cancel,
                #[cfg(feature = "ide")]
                semantic_capture,
            );
        }
        // Fast path 2: module-level incremental reuse (e.g. cold disk `--semantic-cache` baseline).
        if !base.reusable_modules.is_empty() {
            return lower_program_with_baseline(
                modules,
                items,
                types,
                is_ct_flags,
                limits,
                ct,
                base,
                observed.as_ref(),
                cancel,
                #[cfg(feature = "ide")]
                semantic_capture,
            );
        }
    }

    let mut ct = ct;
    let mut thir: Vec<Option<Rc<thir::ThirFn>>> = vec![None; items.fns.len()];
    let mut inferred_fns = 0usize;
    // Pass 1: infer compile-time Type-using functions first so `#(...)`
    // expressions in ordinary functions can evaluate them.
    let mut empty_ct_thir: [Option<Rc<thir::ThirFn>>; 0] = [];
    for (i, _) in items.fns.iter().enumerate() {
        if is_ct_flags[i] {
            check_typeck_cancel(cancel)?;
            inferred_fns += 1;
            thir[i] = infer::infer_fn(
                &items,
                &mut types,
                &mut diags,
                &mut empty_ct_thir,
                None,
                limits,
                thir::FnRef(i as u32),
            )
            .map(Rc::new);
        }
    }
    // Pass 2: infer all remaining functions with access to completed CT-Type THIR.
    for (i, _) in items.fns.iter().enumerate() {
        if !is_ct_flags[i] {
            check_typeck_cancel(cancel)?;
            let ct_ref: Option<&mut dyn ConstEvaluator> = match &mut ct {
                Some(c) => Some(&mut **c),
                None => None,
            };
            inferred_fns += 1;
            let done = infer::infer_fn(
                &items,
                &mut types,
                &mut diags,
                &mut thir,
                ct_ref,
                limits,
                thir::FnRef(i as u32),
            );
            thir[i] = done.map(Rc::new);
        }
    }
    if !diags.is_empty() {
        #[cfg(feature = "ide")]
        if diags_are_recoverable_type_errors(&diags)
            && let Some(capture) = semantic_capture
        {
            capture_partial_semantic_index(
                capture, modules, &items, &mut types, &thir, None, &diags, limits, cancel, None,
            )?;
        }
        return Err(diags);
    }
    check_typeck_cancel(cancel)?;
    infer::check_opaque_return_cycles(&items, &types, &thir, &mut diags);
    if !diags.is_empty() {
        return Err(diags);
    }
    infer::check_defer_suspend_effects(&items, &types, &thir, &mut diags);
    if !diags.is_empty() {
        return Err(diags);
    }
    check_typeck_cancel(cancel)?;
    #[cfg(feature = "ide")]
    let mut semantic_capture = semantic_capture;
    #[cfg(feature = "ide")]
    if semantic_capture
        .as_ref()
        .is_some_and(|cap| cap.on_early_index.is_some())
        && let Some(capture) = semantic_capture.take()
    {
        inferred_fns += capture_semantic_index(
            capture, modules, &items, &mut types, &thir, None, limits, cancel, None,
        )?;
    }
    let mut mono = build::Mono::new(&items, &mut types, &thir, &mut diags, limits, ct);
    mono.lower_foreigns();
    let mut roots = Vec::new();
    let mut root_fn_ids: Vec<Option<FnId>> = vec![None; items.fns.len()];
    let mut total_root_fns = 0usize;
    for (i, f) in items.fns.iter().enumerate() {
        if f.generics.is_empty()
            && !is_ct_flags[i]
            && let Some(id) = mono.instance(thir::FnRef(i as u32), Vec::new(), f.ast.span)
        {
            root_fn_ids[i] = Some(id);
            total_root_fns += 1;
            if f.role == items::FnRoleSpec::Normal {
                roots.push((f.name.clone(), id));
            }
        }
    }
    if mono.run_with_cancel(cancel) {
        check_typeck_cancel(cancel)?;
    }
    let module = std::mem::take(&mut mono.module);
    let source_map = std::mem::take(&mut mono.source_map);
    let mono_shared_hits = mono.mono_shared_hits;
    let mono_distinct_instances = mono.mono_distinct_instances;
    let incremental_stats = IncrementalReuseStats {
        rebuilt_instances: mono.rebuilt_instances,
        missing_maps: mono.missing_maps,
        ..IncrementalReuseStats::default()
    };
    drop(mono);
    if !diags.is_empty() {
        return Err(diags);
    }
    check_typeck_cancel(cancel)?;
    #[cfg(feature = "ide")]
    if let Some(capture) = semantic_capture {
        inferred_fns += capture_semantic_index(
            capture, modules, &items, &mut types, &thir, None, limits, cancel, None,
        )?;
    }
    let observed_baseline = observed.as_ref().map(|obs_ctx| {
        build_fresh_observed_baseline(
            modules,
            &items,
            &types,
            &thir,
            &module,
            &root_fn_ids,
            obs_ctx,
        )
    });
    Ok(Lowered {
        module,
        source_map,
        roots,
        reused_fns: 0,
        total_root_fns,
        reused_certs: Vec::new(),
        mono_shared_hits,
        mono_distinct_instances,
        inferred_fns,
        incremental_stats,
        observed_baseline,
    })
}

fn build_fresh_observed_baseline(
    modules: &[ModuleInput<'_>],
    items: &items::Items<'_>,
    types: &ty::Types,
    thir: &[Option<Rc<thir::ThirFn>>],
    module: &Module,
    root_fn_ids: &[Option<FnId>],
    obs_ctx: &ObservedContext<'_>,
) -> ObservedBaseline {
    let curr = observed::build_current_observed_program(modules, items, obs_ctx);
    let owned_susp_summaries;
    let susp_summaries: &[suspend_summary::ModuleSuspendSummary] =
        if let Some(precomputed) = obs_ctx.suspend_summaries {
            &precomputed.0
        } else {
            owned_susp_summaries = suspend_summary::compute_program_suspend_summaries(modules);
            &owned_susp_summaries
        };
    let thir_uncond_susp =
        infer::finalize::compute_thir_unconditional_dyn_suspend(items, types, thir);
    let fn_uncond_susp: Vec<bool> = items
        .fns
        .iter()
        .enumerate()
        .map(|(i, fdecl)| {
            susp_summaries[fdecl.module.0 as usize].may_suspend(fdecl.ast)
                || thir_uncond_susp.get(i).copied().unwrap_or(false)
        })
        .collect();
    let (_, cl_may_susp) =
        infer::compute_may_suspend_for_cancel_with_seeds(items, types, thir, &fn_uncond_susp, None);
    let (exact_fn_susp, _) =
        infer::finalize::compute_suspend_flags_with_seeds(items, types, thir, &fn_uncond_susp);
    let mut target_fidxs = Vec::new();
    let mut target_fn_ids = Vec::new();
    for (i, id_opt) in root_fn_ids.iter().enumerate() {
        if let Some(id) = *id_opt {
            target_fidxs.push(i);
            target_fn_ids.push(id);
        }
    }
    let domain_analysis = domain_borrow_deps::ProgramDomainBorrowAnalysis::compute(
        items,
        types,
        thir,
        susp_summaries,
        &fn_uncond_susp,
        &cl_may_susp,
        &target_fidxs,
    );
    let body_effects_map = observed::compute_body_effect_summaries(module, &target_fn_ids, &[]);
    let mut dep_index: Option<observed::ResolvedFnDepIndex<'_>> = None;

    let mut fns = std::collections::BTreeMap::new();
    for (i, id_opt) in root_fn_ids.iter().enumerate() {
        let Some(fn_id) = *id_opt else {
            continue;
        };
        let Some(ir_fn) = module.functions.get(fn_id.index()) else {
            continue;
        };
        let fdecl = &items.fns[i];
        let meta = &curr.fn_meta[i];
        let mod_susp = &susp_summaries[fdecl.module.0 as usize];
        let may_susp = exact_fn_susp.get(i).copied().unwrap_or(false)
            || fn_uncond_susp.get(i).copied().unwrap_or(false)
            || incremental::body_contains_suspend(&ir_fn.body);
        let susp_conds = observed::suspend_conditions_for_fn(fdecl, mod_susp);
        let domain_deps =
            domain_analysis.deps_for_fn(i, fdecl, items, types, may_susp, &susp_conds);
        let body_effects = body_effects_map.get(&fn_id).cloned().unwrap_or_default();
        let sig_fp =
            observed::compute_fn_sig_fp(fdecl, meta, items, types, &ir_fn.sig, &module.tys);
        let effect_fp = observed::compute_fn_effect_fp(
            fdecl,
            meta,
            types,
            mod_susp,
            may_susp,
            &domain_deps,
            &body_effects,
        );
        let (resolved_fn_deps, edges_complete) = observed::extract_resolved_fn_deps(
            i,
            fn_id,
            module,
            items,
            &curr,
            root_fn_ids,
            &mut dep_index,
        );
        fns.insert(
            Arc::from(fdecl.name.as_str()),
            Arc::new(FnObservedRecord {
                module_path: meta.module_path.to_string(),
                bare_name: meta.bare_name.to_string(),
                public: meta.public,
                is_top_level: meta.is_top_level,
                is_generic_or_ct_or_inline: meta.is_generic_or_ct_or_inline,
                runtime_ast_fp: meta.runtime_ast_fp,
                spans: Arc::clone(&meta.spans),
                sig_fp,
                effect_fp,
                may_suspend: may_susp,
                deps: Arc::clone(&meta.deps),
                resolved_fn_deps,
                edges_complete,
                domain_summary: domain_analysis.summary_for_fn(i),
                body_effects: Arc::new(body_effects),
            }),
        );
    }

    ObservedBaseline {
        modules: curr.modules,
        module_transitive_non_fn_fps: curr.module_transitive_non_fn_fps,
        module_transitive_text_fps: curr.module_transitive_text_fps,
        fns,
    }
}

#[allow(clippy::too_many_arguments)]
fn lower_program_with_observed_baseline(
    modules: &[ModuleInput<'_>],
    items: items::Items<'_>,
    mut types: ty::Types,
    is_ct_flags: Vec<bool>,
    limits: Limits,
    mut ct: Option<&mut dyn ConstEvaluator>,
    base: IncrementalBaseline<'_>,
    obs_ctx: &ObservedContext<'_>,
    prev_obs: &ObservedBaseline,
    cancel: Option<&zil_base::CancellationToken>,
    #[cfg(feature = "ide")] mut semantic_capture: Option<SemanticCaptureInput<'_>>,
) -> Result<Lowered, Vec<Diagnostic>> {
    check_typeck_cancel(cancel)?;
    let mut diags = Vec::new();
    let curr_obs = observed::build_current_observed_program(modules, &items, obs_ctx);
    let prev_fn_recs: Vec<Option<&Arc<FnObservedRecord>>> = items
        .fns
        .iter()
        .map(|f| prev_obs.fns.get(f.name.as_str()))
        .collect();
    let mut plan = observed::plan_observed_reuse(
        &items,
        &types,
        &is_ct_flags,
        &curr_obs,
        prev_obs,
        &prev_fn_recs,
    );
    let fn_count = items.fns.len();
    let mut thir: Vec<Option<Rc<thir::ThirFn>>> = vec![None; fn_count];
    let mut attempted_infer = vec![false; fn_count];
    #[cfg(feature = "ide")]
    let mut early_extra_inferred = 0usize;
    #[cfg(feature = "ide")]
    let mut precomputed_sigs_fp: Option<zil_base::Fingerprint> = None;
    #[cfg(feature = "ide")]
    let mut any_comptime = false;
    #[cfg(feature = "ide")]
    let mut any_opaque_return = false;

    #[cfg(feature = "ide")]
    let ran_pre_phase_a = semantic_capture.is_some();
    #[cfg(not(feature = "ide"))]
    let ran_pre_phase_a = false;
    #[cfg(feature = "ide")]
    if ran_pre_phase_a {
        let pre_out = run_pre_phase_a_for_semantic_capture_cold(
            modules,
            &items,
            &mut types,
            &is_ct_flags,
            &curr_obs,
            &plan,
            &mut thir,
            &mut attempted_infer,
            &mut diags,
            &mut ct,
            limits,
            cancel,
            &mut semantic_capture,
        )?;
        early_extra_inferred = pre_out.early_extra_inferred;
        precomputed_sigs_fp = pre_out.precomputed_sigs_fp;
        any_comptime = pre_out.any_comptime;
        any_opaque_return = pre_out.any_opaque_return;
    }

    let owned_susp_summaries;
    let susp_summaries: &[suspend_summary::ModuleSuspendSummary] =
        if let Some(precomputed) = obs_ctx.suspend_summaries {
            &precomputed.0
        } else {
            owned_susp_summaries = suspend_summary::compute_program_suspend_summaries(modules);
            &owned_susp_summaries
        };
    let prev_idx = incremental::PrevModuleIndex::with_prev_roots(
        base.prev_module,
        base.prev_source_map,
        base.prev_cert,
        Some(&prev_obs.fns),
    );

    // Phase A: pre-register all non-generic ADTs, foreigns, and root functions,
    // and immediately remap all `ReuseImmediate` root functions.
    let empty_thir: [Option<Rc<thir::ThirFn>>; 0] = [];
    let mut pre_mono = build::Mono::new(&items, &mut types, &empty_thir, &mut diags, limits, None);
    pre_mono.lower_foreigns();
    let mut pre = incremental::pre_register_non_generic_items(&mut pre_mono, &is_ct_flags);
    let mut dep_index: Option<observed::ResolvedFnDepIndex<'_>> = None;

    let mut reused = vec![false; fn_count];
    let mut lowered_dirty = vec![false; fn_count];
    let mut seeded_fn_susp = vec![false; fn_count];
    let mut phase_a_demoted: Vec<usize> = Vec::new();
    #[cfg(feature = "ide")]
    let mut clean_closure_demoted = vec![false; fn_count];
    let mut preserved_obs_demoted = vec![false; fn_count];
    let mut non_clean_phase_a_demoted = false;
    let mut reused_certs: Vec<Option<FunctionCertificate>> =
        vec![None; pre_mono.module.functions.len()];
    let mut reused_fns = 0usize;
    let mut total_root_fns = 0usize;
    let mut eligible_roots = 0usize;
    let mut candidate_roots = 0usize;
    let mut committed_roots = 0usize;

    for (i, f) in items.fns.iter().enumerate() {
        let Some(curr_fn_id) = pre.root_fn_ids[i] else {
            continue;
        };
        total_root_fns += 1;
        let is_imm = matches!(plan.status[i], observed::FnReuseStatus::ReuseImmediate(_));
        let is_clean_closure_imm = plan.clean_closure[i];
        if is_imm {
            eligible_roots += 1;
            if prev_idx.has_unique_candidate(&f.name) {
                candidate_roots += 1;
            }
            let sr = match &plan.status[i] {
                observed::FnReuseStatus::ReuseImmediate(sr) => sr.as_ref(),
                observed::FnReuseStatus::TentativeReuse(_) | observed::FnReuseStatus::Dirty => None,
            };
            match incremental::try_reuse_root_fn(
                &prev_idx,
                &f.name,
                curr_fn_id,
                &pre.root_by_name,
                &pre.adt_by_name,
                &pre.foreign_by_sym,
                sr,
                &mut pre_mono,
            ) {
                incremental::ReuseRootOutcome::Committed(remapped_cert) => {
                    reused[i] = true;
                    reused_fns += 1;
                    committed_roots += 1;
                    if let Some(slot) = reused_certs.get_mut(curr_fn_id.index()) {
                        *slot = remapped_cert;
                    }
                    let func = &pre_mono.module.functions[curr_fn_id.index()];
                    if incremental::body_contains_suspend(&func.body)
                        || prev_fn_recs[i].is_some_and(|r| r.may_suspend)
                    {
                        seeded_fn_susp[i] = true;
                    }
                }
                incremental::ReuseRootOutcome::UnsupportedIrFeature => {
                    // Unmodified `ReuseImmediate` root whose IR could not be remapped only
                    // due to a benign unsupported IR feature (monomorphized non-root callee,
                    // generic ADT, closure/dyn). Demote to Dirty for fresh IR lowering while
                    // preserving its exact observed summary without triggering a full wave cascade.
                    plan.status[i] = observed::FnReuseStatus::Dirty;
                    phase_a_demoted.push(i);
                    if prev_fn_recs[i].is_some() {
                        preserved_obs_demoted[i] = true;
                        #[cfg(feature = "ide")]
                        if is_clean_closure_imm {
                            clean_closure_demoted[i] = true;
                        }
                    } else {
                        non_clean_phase_a_demoted = true;
                    }
                }
                incremental::ReuseRootOutcome::Mismatch => {
                    // Fail-closed rollback: demote to Dirty!
                    plan.status[i] = observed::FnReuseStatus::Dirty;
                    phase_a_demoted.push(i);
                    if is_clean_closure_imm && prev_fn_recs[i].is_some() {
                        #[cfg(feature = "ide")]
                        {
                            clean_closure_demoted[i] = true;
                        }
                        preserved_obs_demoted[i] = true;
                    } else {
                        non_clean_phase_a_demoted = true;
                    }
                }
            }
        }
    }

    if seeded_fn_susp.iter().any(|&s| s) {
        incremental::close_reused_fn_suspends(
            &pre_mono.module,
            &pre.root_fn_ids,
            &reused,
            &mut seeded_fn_susp,
        );
    }
    let mut pre_parts = pre_mono.into_pre_parts();
    if !diags.is_empty() {
        return Err(diags);
    }

    // Pre-seed baseline `BodyDomainSummary` and `BodyEffectSummary` ONLY for
    // already-settled Phase-A reused roots and unmodified `ReuseImmediate` roots whose
    // IR could not be directly remapped (`preserved_obs_demoted`). `TentativeReuse`
    // nodes must NOT be trusted until their own SCC level settles without invalidation.
    let mut seeded_domain_summaries: Vec<Option<Arc<domain_borrow_deps::BodyDomainSummary>>> =
        vec![None; fn_count];
    let mut seeded_body_effects: Vec<Option<Arc<BodyEffectSummary>>> =
        vec![None; pre_parts.module.functions.len()];
    for i in 0..fn_count {
        if (reused[i] || preserved_obs_demoted[i])
            && let Some(prev_rec) = prev_fn_recs[i]
        {
            seeded_domain_summaries[i] = prev_rec.domain_summary.clone();
            seeded_fn_susp[i] |= prev_rec.may_suspend;
            if let Some(fid) = pre.root_fn_ids[i]
                && let Some(slot) = seeded_body_effects.get_mut(fid.index())
            {
                *slot = Some(Arc::clone(&prev_rec.body_effects));
            }
        }
    }

    // Standard Phase B CT pass & dirty generic templates when Pre-Phase-A did not run
    // (ordinary CLI check/build without semantic capture).
    if !ran_pre_phase_a {
        let mut empty_ct_thir: [Option<Rc<thir::ThirFn>>; 0] = [];
        for i in 0..fn_count {
            if is_ct_flags[i] {
                check_typeck_cancel(cancel)?;
                attempted_infer[i] = true;
                thir[i] = infer::infer_fn(
                    &items,
                    &mut types,
                    &mut diags,
                    &mut empty_ct_thir,
                    None,
                    limits,
                    thir::FnRef(i as u32),
                )
                .map(Rc::new);
            }
        }
        if !diags.is_empty() {
            return Err(diags);
        }
        for &i in &plan.dirty_generic_fns {
            if !is_ct_flags[i] && thir[i].is_none() {
                check_typeck_cancel(cancel)?;
                attempted_infer[i] = true;
                let ct_ref: Option<&mut dyn ConstEvaluator> = match &mut ct {
                    Some(c) => Some(&mut **c),
                    None => None,
                };
                thir[i] = infer::infer_fn(
                    &items,
                    &mut types,
                    &mut diags,
                    &mut thir,
                    ct_ref,
                    limits,
                    thir::FnRef(i as u32),
                )
                .map(Rc::new);
            }
        }
        if !diags.is_empty() {
            return Err(diags);
        }
    }

    #[cfg(feature = "ide")]
    let can_prove_exact_type_error =
        !any_comptime && !any_opaque_return && !non_clean_phase_a_demoted;

    let mut inferred_generic_mods: HashSet<usize> = HashSet::new();
    let mut scc_dirty = plan.scc_initially_dirty.clone();
    if non_clean_phase_a_demoted {
        // Fail closed if any span-remapped `ReuseImmediate` root failed Phase A remapping.
        scc_dirty.fill(true);
    }
    let mut settled_tentative = vec![false; fn_count];
    let mut wave_computed_records: Vec<Option<Arc<FnObservedRecord>>> = vec![None; fn_count];
    let mut deferred_dirty: Vec<usize> = Vec::new();
    let mut total_phase_c_reinferred = 0usize;
    let mut total_rebuilt_instances = 0usize;
    let mut total_missing_maps = 0usize;

    for (level_idx, level_sccs) in plan.scc_levels.iter().enumerate() {
        check_typeck_cancel(cancel)?;
        // Settle all surviving `!scc_dirty` tentative SCCs at this level first:
        // every producer SCC strictly below this level has already finalized with
        // unchanged `(sig_fp, effect_fp)`, so their baseline summaries are exact.
        for &cid in level_sccs {
            if !scc_dirty[cid] {
                for &member in &plan.scc_members[cid] {
                    if matches!(
                        plan.status[member],
                        observed::FnReuseStatus::TentativeReuse(_)
                    ) && let Some(prev_rec) = prev_fn_recs[member]
                    {
                        settled_tentative[member] = true;
                        seeded_domain_summaries[member] = prev_rec.domain_summary.clone();
                        seeded_fn_susp[member] = prev_rec.may_suspend;
                        if let Some(mfid) = pre.root_fn_ids[member]
                            && let Some(slot) = seeded_body_effects.get_mut(mfid.index())
                        {
                            *slot = Some(Arc::clone(&prev_rec.body_effects));
                        }
                    }
                }
            }
        }

        let wave_sccs: Vec<usize> = level_sccs
            .iter()
            .copied()
            .filter(|&cid| scc_dirty[cid])
            .collect();
        if wave_sccs.is_empty() {
            continue;
        }

        let mut wave_dirty: Vec<usize> = Vec::new();
        for &cid in &wave_sccs {
            for &member in &plan.scc_members[cid] {
                if matches!(
                    plan.status[member],
                    observed::FnReuseStatus::TentativeReuse(_)
                ) {
                    plan.status[member] = observed::FnReuseStatus::Dirty;
                    seeded_domain_summaries[member] = None;
                    seeded_fn_susp[member] = false;
                    if let Some(mfid) = pre.root_fn_ids[member]
                        && let Some(slot) = seeded_body_effects.get_mut(mfid.index())
                    {
                        *slot = None;
                    }
                }
                wave_dirty.push(member);
            }
        }
        wave_dirty.sort_unstable();
        wave_dirty.dedup();

        // Functions whose `seeded_fn_susp` is known exact during this level:
        // ONLY Phase-A reused/clean-closure roots and already-settled tentative roots
        // (never unsettled higher-level `TentativeReuse` nodes whose producers may flip).
        let known_susp_mask: Vec<bool> = (0..fn_count)
            .map(|k| reused[k] || preserved_obs_demoted[k] || settled_tentative[k])
            .collect();

        // Infer generic templates in modules transitively imported by this level's dirty fns.
        let mut work: Vec<usize> = Vec::new();
        for &i in &wave_dirty {
            let m = items.fns[i].module.0 as usize;
            if inferred_generic_mods.insert(m) {
                work.push(m);
            }
        }
        let mut new_generic_mods: Vec<usize> = work.clone();
        while let Some(m) = work.pop() {
            if let Some(scope) = items.modules.get(m) {
                for &imp_mid in scope.imports.values() {
                    let idx = imp_mid.0 as usize;
                    if inferred_generic_mods.insert(idx) {
                        work.push(idx);
                        new_generic_mods.push(idx);
                    }
                }
            }
        }
        for (i, f) in items.fns.iter().enumerate() {
            if !is_ct_flags[i]
                && !f.generics.is_empty()
                && !attempted_infer[i]
                && thir[i].is_none()
                && new_generic_mods.contains(&(f.module.0 as usize))
            {
                attempted_infer[i] = true;
                let ct_ref: Option<&mut dyn ConstEvaluator> = match &mut ct {
                    Some(c) => Some(&mut **c),
                    None => None,
                };
                thir[i] = infer::infer_fn(
                    &items,
                    &mut types,
                    &mut diags,
                    &mut thir,
                    ct_ref,
                    limits,
                    thir::FnRef(i as u32),
                )
                .map(Rc::new);
            }
        }
        // Infer all non-generic dirty functions in this level.
        for &i in &wave_dirty {
            check_typeck_cancel(cancel)?;
            if is_ct_flags[i] || attempted_infer[i] || thir[i].is_some() {
                continue;
            }
            let f = &items.fns[i];
            if !f.generics.is_empty() {
                continue;
            }
            attempted_infer[i] = true;
            let ct_ref: Option<&mut dyn ConstEvaluator> = match &mut ct {
                Some(c) => Some(&mut **c),
                None => None,
            };
            thir[i] = infer::infer_fn(
                &items,
                &mut types,
                &mut diags,
                &mut thir,
                ct_ref,
                limits,
                thir::FnRef(i as u32),
            )
            .map(Rc::new);
        }
        if !diags.is_empty() {
            #[cfg(feature = "ide")]
            if can_prove_exact_type_error
                && diags_are_recoverable_type_errors(&diags)
                && let Some(capture) = semantic_capture.take()
            {
                capture_wave_partial_error_cold(
                    modules,
                    &items,
                    &mut types,
                    &is_ct_flags,
                    &plan,
                    &mut thir,
                    &mut attempted_infer,
                    &clean_closure_demoted,
                    &reused,
                    &mut diags,
                    &mut ct,
                    limits,
                    cancel,
                    precomputed_sigs_fp,
                    capture,
                )?;
            }
            return Err(diags);
        }

        // Fast path: if no unsettled `TentativeReuse` SCCs exist in any strictly higher
        // level, no consumer can be early-cut-off by this wave. Defer lowering to the
        // single Phase D `final_mono` pass and compute exact observed records once after
        // final lowering, eliminating redundant intermediate `Mono` & fixed-point passes.
        let has_higher_tentative = plan.scc_levels[level_idx + 1..].iter().any(|lvl| {
            lvl.iter().any(|&cid| {
                !scc_dirty[cid]
                    && plan.scc_members[cid].iter().any(|&m| {
                        matches!(plan.status[m], observed::FnReuseStatus::TentativeReuse(_))
                    })
            })
        });
        if !has_higher_tentative {
            deferred_dirty.extend(wave_dirty.iter().copied());
            continue;
        }

        // Lower ONLY this level's dirty root functions (without final cancel pruning yet).
        {
            let ct_ref: Option<&mut dyn ConstEvaluator> = match &mut ct {
                Some(c) => Some(&mut **c),
                None => None,
            };
            let mut mono = build::Mono::resume_from_pre_parts(
                pre_parts,
                &items,
                &mut types,
                &mut thir,
                seeded_fn_susp.clone(),
                known_susp_mask.clone(),
                &mut diags,
                limits,
                ct_ref,
            );
            for &i in &wave_dirty {
                let f = &items.fns[i];
                if !f.generics.is_empty() || is_ct_flags[i] || lowered_dirty[i] {
                    continue;
                }
                if let Some(id) = pre.root_fn_ids[i] {
                    mono.enqueue_registered_root(thir::FnRef(i as u32), id);
                    lowered_dirty[i] = true;
                } else if let Some(id) =
                    mono.instance(thir::FnRef(i as u32), Vec::new(), f.ast.span)
                {
                    total_root_fns += 1;
                    lowered_dirty[i] = true;
                    if f.role == items::FnRoleSpec::Normal {
                        pre.roots.push((f.name.clone(), id));
                    }
                }
            }
            if mono.drain_queues_with_cancel(cancel) {
                check_typeck_cancel(cancel)?;
            }
            total_phase_c_reinferred += mono.reinferred_roots;
            total_rebuilt_instances += mono.rebuilt_instances;
            total_missing_maps += mono.missing_maps;
            pre_parts = mono.into_pre_parts();
        }
        if !diags.is_empty() {
            return Err(diags);
        }

        // Compute fresh semantic `(sig_fp, effect_fp)` for this level's lowered root fns
        // and propagate invalidation strictly upward to consumer SCCs ONLY when changed.
        let wave_roots: Vec<(usize, FnId)> = wave_dirty
            .iter()
            .filter_map(|&i| pre.root_fn_ids[i].map(|id| (i, id)))
            .collect();
        let wave_fidxs: Vec<usize> = wave_roots.iter().map(|&(i, _)| i).collect();
        let wave_fn_ids: Vec<FnId> = wave_roots.iter().map(|&(_, id)| id).collect();

        let thir_uncond_susp =
            infer::finalize::compute_thir_unconditional_dyn_suspend(&items, &types, &thir);
        let fn_uncond_susp: Vec<bool> = items
            .fns
            .iter()
            .enumerate()
            .map(|(i, fdecl)| {
                seeded_fn_susp[i]
                    || susp_summaries[fdecl.module.0 as usize].may_suspend(fdecl.ast)
                    || thir_uncond_susp.get(i).copied().unwrap_or(false)
            })
            .collect();
        let (_, cl_may_susp) = infer::compute_may_suspend_for_cancel_with_seeds(
            &items,
            &types,
            &thir,
            &fn_uncond_susp,
            Some(&known_susp_mask),
        );
        let exact_susp_seed: Vec<bool> = (0..fn_count)
            .map(|k| fn_uncond_susp[k] || (thir[k].is_none() && !known_susp_mask[k]))
            .collect();
        let (exact_fn_susp, _) = infer::finalize::compute_suspend_flags_with_seeds(
            &items,
            &types,
            &thir,
            &exact_susp_seed,
        );
        let domain_analysis =
            domain_borrow_deps::ProgramDomainBorrowAnalysis::compute_with_seeded_summaries(
                &items,
                &types,
                &thir,
                susp_summaries,
                &fn_uncond_susp,
                &cl_may_susp,
                &wave_fidxs,
                &seeded_domain_summaries,
            );
        let wave_body_effects = observed::compute_body_effect_summaries(
            &pre_parts.module,
            &wave_fn_ids,
            &seeded_body_effects,
        );

        let mut fn_changed: HashSet<usize> = HashSet::new();
        for &(i, fn_id) in &wave_roots {
            let fdecl = &items.fns[i];
            let meta = &curr_obs.fn_meta[i];
            let ir_fn = &pre_parts.module.functions[fn_id.index()];
            let mod_susp = &susp_summaries[fdecl.module.0 as usize];
            let may_susp = exact_fn_susp.get(i).copied().unwrap_or(false)
                || fn_uncond_susp.get(i).copied().unwrap_or(false)
                || incremental::body_contains_suspend(&ir_fn.body);
            let susp_conds = observed::suspend_conditions_for_fn(fdecl, mod_susp);
            let domain_deps =
                domain_analysis.deps_for_fn(i, fdecl, &items, &types, may_susp, &susp_conds);
            let body_effects = wave_body_effects.get(&fn_id).cloned().unwrap_or_default();
            let sig_fp = observed::compute_fn_sig_fp(
                fdecl,
                meta,
                &items,
                &types,
                &ir_fn.sig,
                &pre_parts.module.tys,
            );
            let effect_fp = observed::compute_fn_effect_fp(
                fdecl,
                meta,
                &types,
                mod_susp,
                may_susp,
                &domain_deps,
                &body_effects,
            );
            let domain_summary = domain_analysis.summary_for_fn(i);
            let body_effects_arc = Arc::new(body_effects);
            seeded_domain_summaries[i] = domain_summary.clone();
            if fn_id.index() >= seeded_body_effects.len() {
                seeded_body_effects.resize(fn_id.index() + 1, None);
            }
            seeded_body_effects[fn_id.index()] = Some(Arc::clone(&body_effects_arc));
            seeded_fn_susp[i] = may_susp;

            let changed = match prev_fn_recs[i] {
                Some(prev_rec) => {
                    prev_rec.sig_fp != sig_fp
                        || prev_rec.effect_fp != effect_fp
                        || body_effects_arc.has_unmodeled_effect
                }
                None => true,
            };
            if changed {
                fn_changed.insert(i);
            }

            let (resolved_fn_deps, edges_complete) = observed::extract_resolved_fn_deps(
                i,
                fn_id,
                &pre_parts.module,
                &items,
                &curr_obs,
                &pre.root_fn_ids,
                &mut dep_index,
            );
            wave_computed_records[i] = Some(Arc::new(FnObservedRecord {
                module_path: meta.module_path.to_string(),
                bare_name: meta.bare_name.to_string(),
                public: meta.public,
                is_top_level: meta.is_top_level,
                is_generic_or_ct_or_inline: meta.is_generic_or_ct_or_inline,
                runtime_ast_fp: meta.runtime_ast_fp,
                spans: Arc::clone(&meta.spans),
                sig_fp,
                effect_fp,
                may_suspend: may_susp,
                deps: Arc::clone(&meta.deps),
                resolved_fn_deps,
                edges_complete,
                domain_summary,
                body_effects: body_effects_arc,
            }));
        }

        for &cid in &wave_sccs {
            let scc_changed = plan.scc_members[cid]
                .iter()
                .any(|&m| pre.root_fn_ids[m].is_none() || fn_changed.contains(&m));
            if scc_changed {
                for &cons_cid in &plan.scc_consumers[cid] {
                    scc_dirty[cons_cid] = true;
                }
            }
        }
    }

    // Phase C: Commit all surviving `TentativeReuse` functions via transactional remapping!
    // Any function whose remapping fails rolls back cleanly and is freshly inferred + lowered.
    let mut fallback_dirty: Vec<usize> = phase_a_demoted;
    fallback_dirty.extend(deferred_dirty);
    let has_tentative_to_commit = plan
        .status
        .iter()
        .any(|s| matches!(s, observed::FnReuseStatus::TentativeReuse(_)));
    if has_tentative_to_commit {
        let mut empty_commit_thir: [Option<Rc<thir::ThirFn>>; 0] = [];
        let mut commit_mono = build::Mono::resume_from_pre_parts(
            pre_parts,
            &items,
            &mut types,
            &mut empty_commit_thir,
            seeded_fn_susp.clone(),
            reused.clone(),
            &mut diags,
            limits,
            None,
        );
        for (i, f) in items.fns.iter().enumerate() {
            let Some(curr_fn_id) = pre.root_fn_ids[i] else {
                continue;
            };
            if matches!(plan.status[i], observed::FnReuseStatus::TentativeReuse(_)) {
                eligible_roots += 1;
                if prev_idx.has_unique_candidate(&f.name) {
                    candidate_roots += 1;
                }
                let sr = match &plan.status[i] {
                    observed::FnReuseStatus::TentativeReuse(sr) => sr.as_ref(),
                    observed::FnReuseStatus::ReuseImmediate(_) | observed::FnReuseStatus::Dirty => {
                        None
                    }
                };
                match incremental::try_reuse_root_fn(
                    &prev_idx,
                    &f.name,
                    curr_fn_id,
                    &pre.root_by_name,
                    &pre.adt_by_name,
                    &pre.foreign_by_sym,
                    sr,
                    &mut commit_mono,
                ) {
                    incremental::ReuseRootOutcome::Committed(remapped_cert) => {
                        reused[i] = true;
                        reused_fns += 1;
                        committed_roots += 1;
                        if let Some(slot) = reused_certs.get_mut(curr_fn_id.index()) {
                            *slot = remapped_cert;
                        }
                        let func = &commit_mono.module.functions[curr_fn_id.index()];
                        if incremental::body_contains_suspend(&func.body) {
                            seeded_fn_susp[i] = true;
                        }
                    }
                    incremental::ReuseRootOutcome::UnsupportedIrFeature
                        if settled_tentative[i] && prev_fn_recs[i].is_some() =>
                    {
                        plan.status[i] = observed::FnReuseStatus::Dirty;
                        preserved_obs_demoted[i] = true;
                        fallback_dirty.push(i);
                    }
                    incremental::ReuseRootOutcome::UnsupportedIrFeature
                    | incremental::ReuseRootOutcome::Mismatch => {
                        plan.status[i] = observed::FnReuseStatus::Dirty;
                        seeded_domain_summaries[i] = None;
                        seeded_fn_susp[i] = false;
                        if let Some(slot) = seeded_body_effects.get_mut(curr_fn_id.index()) {
                            *slot = None;
                        }
                        fallback_dirty.push(i);
                    }
                }
            }
        }
        if seeded_fn_susp.iter().any(|&s| s)
            || commit_mono.module.functions.len() > pre.root_fn_ids.len()
        {
            incremental::close_reused_fn_suspends(
                &commit_mono.module,
                &pre.root_fn_ids,
                &reused,
                &mut seeded_fn_susp,
            );
        }
        pre_parts = commit_mono.into_pre_parts();
    }
    if !diags.is_empty() {
        return Err(diags);
    }

    // Infer any fallback-rolled-back functions before final lowering.
    for &i in &fallback_dirty {
        if !is_ct_flags[i] && thir[i].is_none() {
            let ct_ref: Option<&mut dyn ConstEvaluator> = match &mut ct {
                Some(c) => Some(&mut **c),
                None => None,
            };
            thir[i] = infer::infer_fn(
                &items,
                &mut types,
                &mut diags,
                &mut thir,
                ct_ref,
                limits,
                thir::FnRef(i as u32),
            )
            .map(Rc::new);
        }
    }
    if !diags.is_empty() {
        return Err(diags);
    }

    infer::check_opaque_return_cycles(&items, &types, &thir, &mut diags);
    if !diags.is_empty() {
        return Err(diags);
    }
    infer::check_defer_suspend_effects_with_seeds(
        &items,
        &types,
        &thir,
        &seeded_fn_susp,
        &mut diags,
    );
    if !diags.is_empty() {
        return Err(diags);
    }

    let phase_b_reinferred = reused
        .iter()
        .enumerate()
        .filter(|&(i, &was_reused)| was_reused && thir[i].is_some())
        .count();

    // Phase D: Enqueue any deferred or fallback dirty roots, drain queues, and run
    // whole-module cancel pruning. When no lowering work remains, pass an empty
    // THIR slice so `resume_from_pre_parts` skips redundant suspend pre-analysis.
    let phase_d_has_work = pre_parts.has_pending_work()
        || fallback_dirty.iter().any(|&i| {
            let f = &items.fns[i];
            f.generics.is_empty() && !is_ct_flags[i] && !lowered_dirty[i]
        });
    let mut empty_final_thir: [Option<Rc<thir::ThirFn>>; 0] = [];
    let final_thir: &mut [Option<Rc<thir::ThirFn>>] = if phase_d_has_work {
        &mut thir
    } else {
        &mut empty_final_thir
    };
    let mut final_mono = build::Mono::resume_from_pre_parts(
        pre_parts,
        &items,
        &mut types,
        final_thir,
        seeded_fn_susp.clone(),
        reused.clone(),
        &mut diags,
        limits,
        ct,
    );
    for &i in &fallback_dirty {
        let f = &items.fns[i];
        if !f.generics.is_empty() || is_ct_flags[i] || lowered_dirty[i] {
            continue;
        }
        if let Some(id) = pre.root_fn_ids[i] {
            final_mono.enqueue_registered_root(thir::FnRef(i as u32), id);
            lowered_dirty[i] = true;
        } else if let Some(id) = final_mono.instance(thir::FnRef(i as u32), Vec::new(), f.ast.span)
        {
            total_root_fns += 1;
            lowered_dirty[i] = true;
            if f.role == items::FnRoleSpec::Normal {
                pre.roots.push((f.name.clone(), id));
            }
        }
    }
    if final_mono.run_with_cancel(cancel) {
        check_typeck_cancel(cancel)?;
    }
    let module = std::mem::take(&mut final_mono.module);
    let source_map = std::mem::take(&mut final_mono.source_map);
    let mono_shared_hits = final_mono.mono_shared_hits;
    let mono_distinct_instances = final_mono.mono_distinct_instances;
    let phase_c_reinferred = total_phase_c_reinferred + final_mono.reinferred_roots;
    let reinferred_roots = phase_b_reinferred + phase_c_reinferred;
    let rebuilt_instances = total_rebuilt_instances + final_mono.rebuilt_instances;
    let missing_maps = total_missing_maps + final_mono.missing_maps;
    let pruned_cancel_fns = std::mem::take(&mut final_mono.pruned_cancel_fns);
    drop(final_mono);

    if !diags.is_empty() {
        return Err(diags);
    }
    if phase_c_reinferred > 0 {
        infer::check_opaque_return_cycles(&items, &types, &thir, &mut diags);
        if !diags.is_empty() {
            return Err(diags);
        }
        infer::check_defer_suspend_effects_with_seeds(
            &items,
            &types,
            &thir,
            &seeded_fn_susp,
            &mut diags,
        );
        if !diags.is_empty() {
            return Err(diags);
        }
    }
    reused_certs.resize(module.functions.len(), None);
    for fn_id in pruned_cancel_fns {
        if let Some(slot) = reused_certs.get_mut(fn_id.index()) {
            *slot = None;
        }
    }

    // Compute exact domain + body effect summaries ONLY for genuinely dirty roots
    // lowered in Phase D (skipping unmodified reused/preserved roots whose exact
    // observed summaries are already valid in `prev_obs.fns`).
    let fallback_roots: Vec<(usize, FnId)> = pre
        .root_fn_ids
        .iter()
        .enumerate()
        .filter_map(|(i, id_opt)| {
            let fn_id = (*id_opt)?;
            if wave_computed_records[i].is_none()
                && !((reused[i] || preserved_obs_demoted[i]) && prev_fn_recs[i].is_some())
                && thir[i].is_some()
                && module.functions.get(fn_id.index()).is_some()
            {
                Some((i, fn_id))
            } else {
                None
            }
        })
        .collect();
    let (fb_fn_may_susp, fb_fn_uncond_susp, fb_domain_analysis, fb_body_effects) =
        if !fallback_roots.is_empty() {
            let fb_fidxs: Vec<usize> = fallback_roots.iter().map(|&(i, _)| i).collect();
            let fb_fn_ids: Vec<FnId> = fallback_roots.iter().map(|&(_, id)| id).collect();
            let thir_uncond_susp =
                infer::finalize::compute_thir_unconditional_dyn_suspend(&items, &types, &thir);
            let fn_uncond_susp: Vec<bool> = items
                .fns
                .iter()
                .enumerate()
                .map(|(i, fdecl)| {
                    seeded_fn_susp[i]
                        || susp_summaries[fdecl.module.0 as usize].may_suspend(fdecl.ast)
                        || thir_uncond_susp.get(i).copied().unwrap_or(false)
                })
                .collect();
            let (_, cl_may_susp) = infer::compute_may_suspend_for_cancel_with_seeds(
                &items,
                &types,
                &thir,
                &fn_uncond_susp,
                Some(&reused),
            );
            let exact_susp_seed: Vec<bool> = (0..fn_count)
                .map(|k| fn_uncond_susp[k] || (thir[k].is_none() && !reused[k]))
                .collect();
            let (exact_fn_susp, _) = infer::finalize::compute_suspend_flags_with_seeds(
                &items,
                &types,
                &thir,
                &exact_susp_seed,
            );
            let domain_analysis =
                domain_borrow_deps::ProgramDomainBorrowAnalysis::compute_with_seeded_summaries(
                    &items,
                    &types,
                    &thir,
                    susp_summaries,
                    &fn_uncond_susp,
                    &cl_may_susp,
                    &fb_fidxs,
                    &seeded_domain_summaries,
                );
            let body_effects =
                observed::compute_body_effect_summaries(&module, &fb_fn_ids, &seeded_body_effects);
            (
                Some(exact_fn_susp),
                Some(fn_uncond_susp),
                Some(domain_analysis),
                body_effects,
            )
        } else {
            (None, None, None, HashMap::new())
        };

    // Assemble the next `ObservedBaseline` incrementally. When the unique root
    // function name set is identical to `prev_obs.fns` (pigeonhole check via
    // `pre.root_by_name`) and every root produces a record, clone `prev_obs.fns`
    // (zero `String` heap allocations via `Arc<str>` keys) and patch ONLY changed
    // or span-refreshed entries in O(dirty).
    let can_patch_prev_fns = pre.root_by_name.len() == prev_obs.fns.len()
        && pre.root_by_name.values().all(Option::is_some)
        && pre.root_fn_ids.iter().enumerate().all(|(i, id_opt)| {
            let Some(fn_id) = *id_opt else {
                return true;
            };
            prev_fn_recs[i].is_some()
                && (wave_computed_records[i].is_some()
                    || reused[i]
                    || preserved_obs_demoted[i]
                    || (fb_domain_analysis.is_some()
                        && thir[i].is_some()
                        && module.functions.get(fn_id.index()).is_some()))
        });

    let mut next_fns = if can_patch_prev_fns {
        prev_obs.fns.clone()
    } else {
        std::collections::BTreeMap::new()
    };

    for (i, id_opt) in pre.root_fn_ids.iter().enumerate() {
        let Some(fn_id) = *id_opt else {
            continue;
        };
        let fdecl = &items.fns[i];
        let meta = &curr_obs.fn_meta[i];
        if let Some(rec) = wave_computed_records[i].take() {
            next_fns.insert(Arc::from(fdecl.name.as_str()), rec);
        } else if (reused[i] || preserved_obs_demoted[i])
            && let Some(prev_rec) = prev_fn_recs[i]
        {
            if Arc::ptr_eq(&prev_rec.spans, &meta.spans)
                && Arc::ptr_eq(&prev_rec.deps, &meta.deps)
                && prev_rec.runtime_ast_fp == meta.runtime_ast_fp
            {
                if !can_patch_prev_fns {
                    next_fns.insert(Arc::from(fdecl.name.as_str()), Arc::clone(prev_rec));
                }
            } else {
                let mut updated = (**prev_rec).clone();
                updated.spans = Arc::clone(&meta.spans);
                updated.deps = Arc::clone(&meta.deps);
                updated.runtime_ast_fp = meta.runtime_ast_fp;
                next_fns.insert(Arc::from(fdecl.name.as_str()), Arc::new(updated));
            }
        } else if let Some(ref domain_analysis) = fb_domain_analysis
            && thir[i].is_some()
            && let Some(ir_fn) = module.functions.get(fn_id.index())
        {
            // Fallback or deferred dirty fn lowered in Phase D: compute exact record with full domain analysis.
            let body_effects = fb_body_effects.get(&fn_id).cloned().unwrap_or_default();
            let mod_susp = &susp_summaries[fdecl.module.0 as usize];
            let may_susp = fb_fn_may_susp
                .as_ref()
                .and_then(|v| v.get(i).copied())
                .unwrap_or(false)
                || fb_fn_uncond_susp
                    .as_ref()
                    .and_then(|v| v.get(i).copied())
                    .unwrap_or(false)
                || incremental::body_contains_suspend(&ir_fn.body);
            let susp_conds = observed::suspend_conditions_for_fn(fdecl, mod_susp);
            let domain_deps =
                domain_analysis.deps_for_fn(i, fdecl, &items, &types, may_susp, &susp_conds);
            let sig_fp =
                observed::compute_fn_sig_fp(fdecl, meta, &items, &types, &ir_fn.sig, &module.tys);
            let effect_fp = observed::compute_fn_effect_fp(
                fdecl,
                meta,
                &types,
                mod_susp,
                may_susp,
                &domain_deps,
                &body_effects,
            );
            let (resolved_fn_deps, edges_complete) = observed::extract_resolved_fn_deps(
                i,
                fn_id,
                &module,
                &items,
                &curr_obs,
                &pre.root_fn_ids,
                &mut dep_index,
            );
            next_fns.insert(
                Arc::from(fdecl.name.as_str()),
                Arc::new(FnObservedRecord {
                    module_path: meta.module_path.to_string(),
                    bare_name: meta.bare_name.to_string(),
                    public: meta.public,
                    is_top_level: meta.is_top_level,
                    is_generic_or_ct_or_inline: meta.is_generic_or_ct_or_inline,
                    runtime_ast_fp: meta.runtime_ast_fp,
                    spans: Arc::clone(&meta.spans),
                    sig_fp,
                    effect_fp,
                    may_suspend: may_susp,
                    deps: Arc::clone(&meta.deps),
                    resolved_fn_deps,
                    edges_complete,
                    domain_summary: domain_analysis.summary_for_fn(i),
                    body_effects: Arc::new(body_effects),
                }),
            );
        }
        // Fail-closed: if a fallback root had no THIR, omit it from `next_fns` so
        // the next compilation treats it as Dirty rather than caching incomplete summaries.
    }

    #[cfg(feature = "ide")]
    let mut extra_inferred = early_extra_inferred;
    #[cfg(feature = "ide")]
    if let Some(capture) = semantic_capture {
        extra_inferred += capture_semantic_index(
            capture,
            modules,
            &items,
            &mut types,
            &thir,
            Some(&reused),
            limits,
            cancel,
            precomputed_sigs_fp,
        )?;
    }
    #[cfg(not(feature = "ide"))]
    let extra_inferred = 0usize;
    let inferred_fns = thir.iter().filter(|o| o.is_some()).count() + extra_inferred;

    let next_observed = ObservedBaseline {
        modules: curr_obs.modules,
        module_transitive_non_fn_fps: curr_obs.module_transitive_non_fn_fps,
        module_transitive_text_fps: curr_obs.module_transitive_text_fps,
        fns: next_fns,
    };

    Ok(Lowered {
        module,
        source_map,
        roots: pre.roots,
        reused_fns,
        total_root_fns,
        reused_certs,
        mono_shared_hits,
        mono_distinct_instances,
        inferred_fns,
        incremental_stats: IncrementalReuseStats {
            eligible_roots,
            candidate_roots,
            committed_roots,
            reinferred_roots,
            rebuilt_instances,
            remapped_instances: committed_roots,
            missing_maps,
        },
        observed_baseline: Some(next_observed),
    })
}

#[allow(clippy::too_many_arguments)]
fn lower_program_with_baseline(
    modules: &[ModuleInput<'_>],
    items: items::Items<'_>,
    mut types: ty::Types,
    is_ct_flags: Vec<bool>,
    limits: Limits,
    mut ct: Option<&mut dyn ConstEvaluator>,
    base: IncrementalBaseline<'_>,
    observed: Option<&ObservedContext<'_>>,
    cancel: Option<&zil_base::CancellationToken>,
    #[cfg(feature = "ide")] semantic_capture: Option<SemanticCaptureInput<'_>>,
) -> Result<Lowered, Vec<Diagnostic>> {
    check_typeck_cancel(cancel)?;
    let mut diags = Vec::new();
    let prev_idx =
        incremental::PrevModuleIndex::new(base.prev_module, base.prev_source_map, base.prev_cert);

    // Phase A: pre-register all non-generic ADTs, foreigns, and root functions,
    // and reuse lowered bodies for clean modules BEFORE running `infer_fn`.
    let empty_thir: [Option<Rc<thir::ThirFn>>; 0] = [];
    let mut pre_mono = build::Mono::new(&items, &mut types, &empty_thir, &mut diags, limits, None);
    pre_mono.lower_foreigns();
    let mut pre = incremental::pre_register_non_generic_items(&mut pre_mono, &is_ct_flags);

    let fn_count = items.fns.len();
    let mut reused = vec![false; fn_count];
    let mut seeded_fn_susp = vec![false; fn_count];
    let mut reused_certs: Vec<Option<FunctionCertificate>> =
        vec![None; pre_mono.module.functions.len()];
    let mut reused_fns = 0usize;
    let mut total_root_fns = 0usize;
    let mut eligible_roots = 0usize;
    let mut candidate_roots = 0usize;
    let mut committed_roots = 0usize;

    for (i, f) in items.fns.iter().enumerate() {
        let Some(curr_fn_id) = pre.root_fn_ids[i] else {
            continue;
        };
        total_root_fns += 1;
        if base.reusable_modules.contains(&(f.module.0 as usize)) {
            eligible_roots += 1;
            if prev_idx.has_unique_candidate(&f.name) {
                candidate_roots += 1;
            }
            if let incremental::ReuseRootOutcome::Committed(remapped_cert) =
                incremental::try_reuse_root_fn(
                    &prev_idx,
                    &f.name,
                    curr_fn_id,
                    &pre.root_by_name,
                    &pre.adt_by_name,
                    &pre.foreign_by_sym,
                    None,
                    &mut pre_mono,
                )
            {
                reused[i] = true;
                reused_fns += 1;
                committed_roots += 1;
                if let Some(slot) = reused_certs.get_mut(curr_fn_id.index()) {
                    *slot = remapped_cert;
                }
                let func = &pre_mono.module.functions[curr_fn_id.index()];
                if incremental::body_contains_suspend(&func.body) {
                    seeded_fn_susp[i] = true;
                }
            }
        }
    }
    incremental::close_reused_fn_suspends(
        &pre_mono.module,
        &pre.root_fn_ids,
        &reused,
        &mut seeded_fn_susp,
    );

    let pre_parts = pre_mono.into_pre_parts();
    if !diags.is_empty() {
        return Err(diags);
    }

    // Determine which modules are transitively imported by any non-reused (dirty)
    // function's module so generic templates in untouched leaf modules are skipped too.
    let mut dirty_mods: HashSet<usize> = HashSet::new();
    for (i, f) in items.fns.iter().enumerate() {
        if !reused[i]
            && (!f.generics.is_empty() && !base.reusable_modules.contains(&(f.module.0 as usize))
                || f.generics.is_empty())
        {
            dirty_mods.insert(f.module.0 as usize);
        }
    }
    let mut needed_generic_mods: HashSet<usize> = dirty_mods.clone();
    let mut work: Vec<usize> = dirty_mods.into_iter().collect();
    while let Some(m) = work.pop() {
        if let Some(scope) = items.modules.get(m) {
            for &imp_mid in scope.imports.values() {
                let idx = imp_mid.0 as usize;
                if needed_generic_mods.insert(idx) {
                    work.push(idx);
                }
            }
        }
    }

    // Phase B: run `infer_fn` ONLY on non-reused functions (and generic templates
    // reachable from dirty modules). Any reused root or untouched generic template
    // whose THIR is later demanded during monomorphization is inferred lazily on demand.
    let mut thir: Vec<Option<Rc<thir::ThirFn>>> = vec![None; fn_count];
    let mut empty_ct_thir: [Option<Rc<thir::ThirFn>>; 0] = [];
    for i in 0..fn_count {
        if is_ct_flags[i] {
            check_typeck_cancel(cancel)?;
            thir[i] = infer::infer_fn(
                &items,
                &mut types,
                &mut diags,
                &mut empty_ct_thir,
                None,
                limits,
                thir::FnRef(i as u32),
            )
            .map(Rc::new);
        }
    }
    for i in 0..fn_count {
        if is_ct_flags[i] || reused[i] {
            continue;
        }
        check_typeck_cancel(cancel)?;
        let f = &items.fns[i];
        if !f.generics.is_empty()
            && base.reusable_modules.contains(&(f.module.0 as usize))
            && !needed_generic_mods.contains(&(f.module.0 as usize))
        {
            continue;
        }
        let ct_ref: Option<&mut dyn ConstEvaluator> = match &mut ct {
            Some(c) => Some(&mut **c),
            None => None,
        };
        thir[i] = infer::infer_fn(
            &items,
            &mut types,
            &mut diags,
            &mut thir,
            ct_ref,
            limits,
            thir::FnRef(i as u32),
        )
        .map(Rc::new);
    }
    if !diags.is_empty() {
        return Err(diags);
    }
    infer::check_opaque_return_cycles(&items, &types, &thir, &mut diags);
    if !diags.is_empty() {
        return Err(diags);
    }
    infer::check_defer_suspend_effects_with_seeds(
        &items,
        &types,
        &thir,
        &seeded_fn_susp,
        &mut diags,
    );
    if !diags.is_empty() {
        return Err(diags);
    }

    let phase_b_reinferred = reused
        .iter()
        .enumerate()
        .filter(|&(i, &was_reused)| was_reused && thir[i].is_some())
        .count();

    // Phase C: resume `Mono` with the full pre-populated interning tables and queues,
    // and lower ONLY the dirty non-reused roots (plus any closures, `dyn` vtable slots,
    // or generic/scoped instances demanded during lowering).
    let mut mono = build::Mono::resume_from_pre_parts(
        pre_parts,
        &items,
        &mut types,
        &mut thir,
        seeded_fn_susp.clone(),
        reused.clone(),
        &mut diags,
        limits,
        ct,
    );
    for (i, f) in items.fns.iter().enumerate() {
        if let Some(id) = pre.root_fn_ids[i] {
            if !reused[i] {
                mono.enqueue_registered_root(thir::FnRef(i as u32), id);
            }
        } else if f.generics.is_empty()
            && !is_ct_flags[i]
            && let Some(id) = mono.instance(thir::FnRef(i as u32), Vec::new(), f.ast.span)
        {
            total_root_fns += 1;
            if f.role == items::FnRoleSpec::Normal {
                pre.roots.push((f.name.clone(), id));
            }
        }
    }
    if mono.run_with_cancel(cancel) {
        check_typeck_cancel(cancel)?;
    }
    let module = std::mem::take(&mut mono.module);
    let source_map = std::mem::take(&mut mono.source_map);
    let mono_shared_hits = mono.mono_shared_hits;
    let mono_distinct_instances = mono.mono_distinct_instances;
    let phase_c_reinferred = mono.reinferred_roots;
    let reinferred_roots = phase_b_reinferred + phase_c_reinferred;
    let rebuilt_instances = mono.rebuilt_instances;
    let missing_maps = mono.missing_maps;
    let pruned_cancel_fns = std::mem::take(&mut mono.pruned_cancel_fns);
    drop(mono);

    if !diags.is_empty() {
        return Err(diags);
    }
    if phase_c_reinferred > 0 {
        infer::check_opaque_return_cycles(&items, &types, &thir, &mut diags);
        if !diags.is_empty() {
            return Err(diags);
        }
        infer::check_defer_suspend_effects_with_seeds(
            &items,
            &types,
            &thir,
            &seeded_fn_susp,
            &mut diags,
        );
        if !diags.is_empty() {
            return Err(diags);
        }
    }
    reused_certs.resize(module.functions.len(), None);
    for fn_id in pruned_cancel_fns {
        if let Some(slot) = reused_certs.get_mut(fn_id.index()) {
            *slot = None;
        }
    }
    #[cfg(feature = "ide")]
    let extra_inferred = if let Some(capture) = semantic_capture {
        capture_semantic_index(
            capture,
            modules,
            &items,
            &mut types,
            &thir,
            Some(&reused),
            limits,
            cancel,
            None,
        )?
    } else {
        0
    };
    #[cfg(not(feature = "ide"))]
    let extra_inferred = 0usize;
    let inferred_fns = thir.iter().filter(|o| o.is_some()).count() + extra_inferred;
    let observed_baseline = observed.map(|obs_ctx| {
        build_fresh_observed_baseline(
            modules,
            &items,
            &types,
            &thir,
            &module,
            &pre.root_fn_ids,
            obs_ctx,
        )
    });
    Ok(Lowered {
        module,
        source_map,
        roots: pre.roots,
        reused_fns,
        total_root_fns,
        reused_certs,
        mono_shared_hits,
        mono_distinct_instances,
        inferred_fns,
        incremental_stats: IncrementalReuseStats {
            eligible_roots,
            candidate_roots,
            committed_roots,
            reinferred_roots,
            rebuilt_instances,
            remapped_instances: committed_roots,
            missing_maps,
        },
        observed_baseline,
    })
}

/// Parses and lowers a single source text (tests and tools).
pub fn lower_source(path: &str, text: &str) -> Result<Lowered, Vec<Diagnostic>> {
    lower_source_with_ct(path, text, None)
}

/// Parses and lowers a single source text with a compile-time evaluator.
pub fn lower_source_with_ct(
    path: &str,
    text: &str,
    ct: Option<&mut dyn ConstEvaluator>,
) -> Result<Lowered, Vec<Diagnostic>> {
    let unit = SourceUnit {
        file_id: FileId(0),
        module_id: ModuleId(0),
        path: path.to_string(),
        text: text.to_string(),
    };
    let parsed = zil_syntax::parse(&unit).into_result()?;
    lower_module_with_ct(&parsed, Limits::default(), ct)
}

/// Parses and lowers multiple named modules `(module_path, source_text)`.
pub fn lower_sources(
    sources: &[(&str, &str)],
    ct: Option<&mut dyn ConstEvaluator>,
) -> Result<Lowered, Vec<Diagnostic>> {
    let mut parsed = Vec::with_capacity(sources.len());
    for (i, (path, text)) in sources.iter().enumerate() {
        let unit = SourceUnit {
            file_id: FileId(i as u32),
            module_id: ModuleId(i as u32),
            path: format!("{path}.zil"),
            text: (*text).to_string(),
        };
        parsed.push((*path, zil_syntax::parse(&unit).into_result()?));
    }
    let inputs: Vec<ModuleInput<'_>> = parsed
        .iter()
        .map(|(path, ast)| ModuleInput {
            path: (*path).to_string(),
            ast,
            resolved_imports: None,
        })
        .collect();
    lower_program(&inputs, Limits::default(), ct)
}
