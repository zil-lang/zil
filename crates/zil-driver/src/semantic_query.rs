//! E7 opt-in semantic query snapshot (`SemanticQuerySnapshot`) and
//! `CompilationSession::semantic_query_snapshot` entry point.
//!
//! Design invariants:
//! - Strictly opt-in: ordinary `compile_*`, `check`, `build`, and `prove` paths
//!   NEVER allocate `SyntaxNameSpans` or build a [`SemanticQuerySnapshot`].
//! - Strict safety separation: [`SemanticQuerySnapshot`] carries an explicit
//!   [`SemanticQueryStatus`] (`Verified`, `TypedUnverified`, `PartialWithErrors`)
//!   and NEVER substitutes for or forges a [`crate::VerifiedProgram`].
//! - Unified single-authority compiler infrastructure:
//!   - Config identity: [`crate::semantic_cache::semantic_config_fingerprint`] (E7.1).
//!   - Cancellation, budget & error classification: unified [`highest_category`] and
//!     cancellation-aware [`RecordedObservations::verify_against_with_cancel`] (E7.2).
//!   - Exact identifier spans: parser-emitted [`zil_syntax::SyntaxNameSpans`] (E7.3).
//!   - Frontend sharing: shares `parse_cache`, module resolution (`resolve_import_target`),
//!     and same-version `diagnose` frontend typecheck work (E7.4).
//!   - Observable telemetry: [`SemanticQueryStats`] on [`CompilationSession`] (E7.5).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use zil_base::{Diagnostic, FileId, Fingerprint, ModuleId, ResultCategory, SourceUnit};
use zil_syntax::SyntaxNameSpans;
use zil_typeck::semantic_index::{self, SemanticIndex, SemanticModuleInput};

pub use zil_typeck::semantic_completion::{
    CompletionCandidate, CompletionResult, CompletionTrigger, CompletionUnavailableReason,
    CompletionVisibility,
};
pub use zil_typeck::semantic_index::{
    DefinitionResult, DocumentSymbolInfo, DocumentSymbolKind, GenericInstantiation, HoverResult,
    InlayHint, InlayHintKind, InlayHintOptions, SEMANTIC_TOKEN_MODIFIERS, SEMANTIC_TOKEN_TYPES,
    SemanticToken, SemanticTokenType, SignatureHelpResult, SignatureInfo, SignatureParamInfo,
    SymbolId, SymbolKind, SymbolLocation, SymbolRecord, TypeQueryResult, WorkspaceSymbolMatch,
    semantic_token_modifier,
};

use crate::input_view::{
    CacheReuseCheck, InputConsistencyError, RecordedInputView, RecordedObservations,
};
use crate::semantic_cache::semantic_config_fingerprint;
use crate::{
    CanonicalModuleKey, CompilationSession, CompileOptions, DiagnosticOutcome, FrontendResult,
    InputError, InputView, ResolvedImportSource, SourceIdentity, SourceOrigin, Stage,
    canonical_file_module_path, compute_diagnosis_snapshot_fp, highest_category,
    normalize_input_path, resolve_import_target,
};
use zil_typeck::ResolvedImportEdge;

/// Verification / completeness classification of a [`SemanticQuerySnapshot`].
///
/// Strictly separates independently safety-verified programs from partial or
/// type-only IDE semantic indices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SemanticQueryStatus {
    /// All modules parsed, type-checked, lowered, AND passed independent
    /// `zil-check` verification (`VerifiedProgram` succeeded).
    Verified,
    /// All modules parsed and type-checked cleanly, but independent safety
    /// verification was either not requested (`verify = false`) or rejected.
    TypedUnverified,
    /// Partial best-effort semantic index built despite recoverable parse or type
    /// errors in one or more modules or functions. Never grants safety admission.
    PartialWithErrors,
}

/// Options controlling [`CompilationSession::semantic_query_snapshot`].
#[derive(Clone, Debug, Default)]
pub struct SemanticQueryOptions {
    /// Underlying compiler options (target, limits, profile, project manifest, cancellation token).
    pub compile: CompileOptions,
    /// When `true`, also runs safety solving & independent `zil-check` verification
    /// when type-checking succeeds (yielding [`SemanticQueryStatus::Verified`]).
    /// When `false` (default), stops after type-checking for fast editor navigation/hover.
    pub verify: bool,
}

impl SemanticQueryOptions {
    pub fn fast(compile: CompileOptions) -> Self {
        Self {
            compile,
            verify: false,
        }
    }

    pub fn verified(compile: CompileOptions) -> Self {
        Self {
            compile,
            verify: true,
        }
    }
}

/// Outcome of [`CompilationSession::semantic_query_snapshot`].
#[derive(Clone, Debug)]
pub enum SemanticQueryOutcome {
    /// Snapshot built or reused cleanly.
    Ready {
        snapshot: Arc<SemanticQuerySnapshot>,
        /// `true` when served directly from the session cache with zero re-typecheck.
        reused: bool,
    },
    /// Request was cancelled via [`CompileOptions::cancellation`].
    Cancelled,
    /// Non-committable failure (transient I/O fault, continuous input drift, or
    /// resource budget exhaustion). Editors MUST preserve any previously valid snapshot.
    NonCommittable {
        outcome: DiagnosticOutcome,
        diagnostics: Vec<Diagnostic>,
    },
}

/// Options controlling [`CompilationSession::complete_at`] (E8-B).
#[derive(Clone, Debug, Default)]
pub struct CompletionOptions {
    /// Underlying compiler options (target, limits, profile, manifest, cancellation token).
    pub compile: CompileOptions,
    /// How completion was triggered (`Invoked`, `TriggerCharacter('.')`, `Incomplete`).
    pub trigger: CompletionTrigger,
    /// Optional cap on returned candidates (`None` = unlimited). When truncated,
    /// [`CompletionResult::is_incomplete`] is `true`.
    pub max_items: Option<usize>,
}

impl CompletionOptions {
    pub fn invoked(compile: CompileOptions) -> Self {
        Self {
            compile,
            trigger: CompletionTrigger::Invoked,
            max_items: None,
        }
    }

    pub fn after_dot(compile: CompileOptions) -> Self {
        Self {
            compile,
            trigger: CompletionTrigger::TriggerCharacter('.'),
            max_items: None,
        }
    }
}

/// Outcome of [`CompilationSession::complete_at`] (E8-B).
#[derive(Clone, Debug)]
pub enum CompletionOutcome {
    /// Completion evaluated against a valid snapshot (note: `result.items` may be empty).
    Ready {
        snapshot: Arc<SemanticQuerySnapshot>,
        /// `true` when served directly from the session semantic cache with zero re-typecheck.
        reused_snapshot: bool,
        result: CompletionResult,
    },
    /// Snapshot is valid, but the requested cursor could not be resolved
    /// (target file not in the entry's module graph, or invalid byte offset).
    Unavailable {
        snapshot: Arc<SemanticQuerySnapshot>,
        reused_snapshot: bool,
        reason: CompletionUnavailableReason,
    },
    /// Request was cancelled via [`CompileOptions::cancellation`].
    Cancelled,
    /// Non-committable failure (transient I/O fault, continuous input drift, or
    /// resource budget exhaustion).
    NonCommittable {
        outcome: DiagnosticOutcome,
        diagnostics: Vec<Diagnostic>,
    },
}

/// Observable execution counters for semantic queries (E7.5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SemanticQueryStats {
    /// Number of cold module parses executed (cache misses in `parse_cache`).
    pub parse_runs: usize,
    /// Number of semantic type-inference runs executed.
    pub typeck_runs: usize,
    /// Number of [`SemanticIndex`] builds executed.
    pub index_builds: usize,
    /// Number of session semantic-query cache hits served without re-typecheck.
    pub cache_hits: usize,
    /// Number of independent Layer-1 `zil-check` verifications executed.
    pub verify_runs: usize,
}

impl SemanticQueryStats {
    pub(crate) fn add_assign(&mut self, other: Self) {
        self.parse_runs += other.parse_runs;
        self.typeck_runs += other.typeck_runs;
        self.index_builds += other.index_builds;
        self.cache_hits += other.cache_hits;
        self.verify_runs += other.verify_runs;
    }
}

/// Truthful compiler-internal frontend execution telemetry covering both
/// `diagnose` and `semantic_query_snapshot` (E7.6).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionFrontendStats {
    /// Plain parses executed without `SyntaxNameSpans`.
    pub parse_plain_runs: usize,
    /// Parses executed with `SyntaxNameSpans`.
    pub parse_name_span_runs: usize,
    /// Exact count of ordinary `infer_fn` executions during lowering.
    pub fn_infer_runs: usize,
    /// Exact count of tolerant `infer_fn_tolerant` executions during direct query builds.
    pub tolerant_fn_infer_runs: usize,
    /// Number of `SemanticIndex` constructions / incremental updates executed.
    pub index_builds: usize,
    /// Number of functions whose `FnSemanticFragment` was reused without rebuilding.
    pub index_reused_fns: usize,
    /// Number of functions whose `FnSemanticFragment` was newly built.
    pub index_rebuilt_fns: usize,
    /// Number of independent Layer-1 `zil-check` verifications executed.
    pub verify_runs: usize,
}

impl SessionFrontendStats {
    pub(crate) fn add_assign(&mut self, other: Self) {
        self.parse_plain_runs += other.parse_plain_runs;
        self.parse_name_span_runs += other.parse_name_span_runs;
        self.fn_infer_runs += other.fn_infer_runs;
        self.tolerant_fn_infer_runs += other.tolerant_fn_infer_runs;
        self.index_builds += other.index_builds;
        self.index_reused_fns += other.index_reused_fns;
        self.index_rebuilt_fns += other.index_rebuilt_fns;
        self.verify_runs += other.verify_runs;
    }
}

/// Freshness verdict for an immutable [`SemanticQuerySnapshot`] checked against
/// a live [`InputView`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotFreshness {
    /// Every observed canonical path, file/dir state, missing-candidate probe, and
    /// file content fingerprint still matches `input`.
    Fresh,
    /// At least one observed input changed content, existence, or symlink target.
    Drifted,
    /// Reading an observed disk input failed with a transient I/O error.
    IoError,
    /// Reading an observed disk input exceeded a configured resource limit.
    ResourceLimit,
    /// Freshness verification was cancelled via [`CancellationToken`].
    Cancelled,
}

/// Immutable, `Send + Sync`, read-only semantic snapshot for editor navigation
/// and type inspection (E7).
#[derive(Clone, Debug)]
pub struct SemanticQuerySnapshot {
    pub entry: PathBuf,
    pub revision: u64,
    pub snapshot_fingerprint: Fingerprint,
    pub status: SemanticQueryStatus,
    pub sources: BTreeMap<FileId, SourceIdentity>,
    pub probed_missing_paths: BTreeSet<PathBuf>,
    pub diagnostics: Vec<Diagnostic>,
    path_to_file: BTreeMap<PathBuf, FileId>,
    observations: Arc<RecordedObservations>,
    index: Arc<SemanticIndex>,
}

impl SemanticQuerySnapshot {
    /// Resolves go-to-definition at `(file, byte_offset)`.
    pub fn definition_at(&self, file: FileId, byte_offset: usize) -> Option<DefinitionResult> {
        self.index.definition_at(file, byte_offset)
    }

    /// Queries the inferred type, callable signature, and generic instantiation
    /// at `(file, byte_offset)`.
    pub fn type_at(&self, file: FileId, byte_offset: usize) -> Option<TypeQueryResult> {
        self.index.type_at(file, byte_offset)
    }

    /// Queries rich hover information at `(file, byte_offset)`.
    pub fn hover_at(&self, file: FileId, byte_offset: usize) -> Option<HoverResult> {
        self.index.hover_at(file, byte_offset)
    }

    /// Evaluates semantic completion at `(file, byte_offset)` directly on this
    /// immutable snapshot with zero recompilation and zero Layer-1 verification (E8-B).
    pub fn complete_at(
        &self,
        file: FileId,
        byte_offset: usize,
        trigger: CompletionTrigger,
        max_items: Option<usize>,
    ) -> Result<CompletionResult, CompletionUnavailableReason> {
        let Some(src) = self.sources.get(&file) else {
            return Err(CompletionUnavailableReason::TargetFileNotInProject);
        };
        self.index
            .complete_at(file, &src.text, byte_offset, trigger, max_items)
    }

    /// Resolves call signature help at `(file, byte_offset)` directly on this
    /// immutable snapshot with zero recompilation and zero Layer-1 verification.
    pub fn signature_help_at(
        &self,
        file: FileId,
        byte_offset: usize,
    ) -> Option<SignatureHelpResult> {
        let src = self.sources.get(&file)?;
        self.index.signature_help_at(file, &src.text, byte_offset)
    }

    /// Collects range-scoped inlay hints for `file` within `start_byte..=end_byte`.
    ///
    /// Returns `Err(true)` if `cancel` is triggered before completion.
    pub fn inlay_hints_in_range(
        &self,
        file: FileId,
        start_byte: usize,
        end_byte: usize,
        options: InlayHintOptions,
        cancel: Option<&zil_base::CancellationToken>,
    ) -> Result<Vec<InlayHint>, bool> {
        self.index
            .inlay_hints_in_range(file, start_byte, end_byte, options, cancel)
    }

    /// Returns the hierarchical document outline for `file`.
    pub fn document_symbols(&self, file: FileId) -> Vec<DocumentSymbolInfo> {
        self.index.document_symbols(file)
    }

    /// Searches non-embedded-std workspace declarations in this snapshot matching
    /// `query`, deduplicated and bounded to `max_results`.
    ///
    /// Returns `Err(true)` if `cancel` is triggered before completion.
    pub fn workspace_symbols(
        &self,
        query: &str,
        max_results: usize,
        cancel: Option<&zil_base::CancellationToken>,
    ) -> Result<Vec<WorkspaceSymbolMatch>, bool> {
        if max_results == 0 {
            return Ok(Vec::new());
        }
        let mut all = self.index.workspace_symbols(query, usize::MAX, cancel)?;
        all.retain(|m| {
            self.sources
                .get(&m.location.file)
                .is_some_and(|src| src.origin != SourceOrigin::EmbeddedStd)
        });
        if all.len() > max_results {
            all.truncate(max_results);
        }
        Ok(all)
    }

    /// Collects sorted, non-overlapping semantic tokens for `file` (optionally
    /// restricted to spans intersecting `range = Some((start_byte, end_byte))`).
    ///
    /// Returns `Err(true)` if `cancel` is triggered before completion.
    pub fn semantic_tokens_for_file(
        &self,
        file: FileId,
        range: Option<(usize, usize)>,
        cancel: Option<&zil_base::CancellationToken>,
    ) -> Result<Vec<SemanticToken>, bool> {
        self.index.semantic_tokens_for_file(file, range, cancel)
    }

    /// Looks up a declared symbol record by its stable [`SymbolId`].
    pub fn symbol_info(&self, id: &SymbolId) -> Option<&SymbolRecord> {
        self.index.symbol_info(id)
    }

    /// Returns instantiated missing trait method headers for the `impl Trait for Target`
    /// block at `impl_span`, or `None` if any requested method cannot be resolved cleanly.
    pub fn instantiated_missing_trait_methods(
        &self,
        impl_span: zil_base::Span,
        missing_names: &[String],
    ) -> Option<Vec<String>> {
        self.index
            .instantiated_missing_trait_methods(impl_span, missing_names)
    }

    /// Total number of declared symbols indexed in this snapshot.
    pub fn symbol_count(&self) -> usize {
        self.index.symbol_count()
    }

    /// Looks up the [`FileId`] for a canonical or raw filesystem path in this snapshot.
    pub fn file_id_for_path(&self, path: &Path) -> Option<FileId> {
        if let Some(&fid) = self.path_to_file.get(path) {
            return Some(fid);
        }
        let norm = normalize_input_path(path);
        self.path_to_file.get(&norm).copied()
    }

    /// Returns the exact immutable [`SourceIdentity`] for `file`.
    pub fn source(&self, file: FileId) -> Option<&SourceIdentity> {
        self.sources.get(&file)
    }

    /// Returns `true` iff this snapshot still matches the caller's `(revision, snapshot_fingerprint)`.
    pub fn is_valid_for(&self, revision: u64, snapshot_fingerprint: Fingerprint) -> bool {
        self.revision == revision && self.snapshot_fingerprint == snapshot_fingerprint
    }

    /// Verifies that every input observed when building this snapshot (canonical path
    /// aliases, file/directory existence, missing candidate probes, and content
    /// fingerprints) still matches `input`.
    pub fn check_freshness(
        &self,
        input: &dyn InputView,
        cancel: Option<&zil_base::CancellationToken>,
    ) -> SnapshotFreshness {
        match self
            .observations
            .verify_for_cache_reuse_with_cancel(input, cancel)
        {
            Ok(CacheReuseCheck::Exact | CacheReuseCheck::ContentMatchVersions(_)) => {
                SnapshotFreshness::Fresh
            }
            Ok(CacheReuseCheck::Cancelled) => SnapshotFreshness::Cancelled,
            Err(InputConsistencyError::Drift(_)) => SnapshotFreshness::Drifted,
            Err(InputConsistencyError::Io(_, _)) => SnapshotFreshness::IoError,
            Err(InputConsistencyError::ResourceLimit(_, _)) => SnapshotFreshness::ResourceLimit,
        }
    }

    /// Returns every observed filesystem path that drifted against `input`, paired
    /// with whether that path currently exists (`true`) or is missing (`false`).
    pub fn drifted_disk_paths(&self, input: &dyn InputView) -> Vec<(PathBuf, bool)> {
        self.observations.drifted_disk_paths(input)
    }

    /// Returns `true` iff this snapshot passed independent Layer-1 `zil-check` verification.
    pub const fn is_verified(&self) -> bool {
        matches!(self.status, SemanticQueryStatus::Verified)
    }

    pub(crate) fn index(&self) -> &SemanticIndex {
        &self.index
    }
}

#[derive(Clone)]
pub(crate) struct CachedSemanticQuery {
    pub(crate) entry: PathBuf,
    pub(crate) options_fp: Fingerprint,
    pub(crate) observations: Arc<RecordedObservations>,
    pub(crate) snapshot: Arc<SemanticQuerySnapshot>,
}

struct LoadedSemanticModule {
    logical_path: String,
    fs_path: Option<PathBuf>,
    file_id: FileId,
    text: Arc<str>,
    ast: Arc<zil_syntax::ast::Module>,
    name_spans: Arc<SyntaxNameSpans>,
    resolved_imports: Vec<ResolvedImportEdge>,
}

/// Classifies non-committable diagnostic categories (`Cancelled`, `ResourceLimit`,
/// `InfraError`) uniformly via [`highest_category`]. Returns `Some(outcome)` when
/// the diagnostics MUST NOT be folded into `PartialWithErrors` or cached.
fn classify_non_committable(
    diags: &[Diagnostic],
    cancel: &zil_base::CancellationToken,
) -> Option<SemanticQueryOutcome> {
    if cancel.is_cancelled() {
        return Some(SemanticQueryOutcome::Cancelled);
    }
    if diags.is_empty() {
        return None;
    }
    match highest_category(diags) {
        ResultCategory::Cancelled => Some(SemanticQueryOutcome::Cancelled),
        ResultCategory::ResourceLimit => Some(SemanticQueryOutcome::NonCommittable {
            outcome: DiagnosticOutcome::ResourceLimit,
            diagnostics: diags.to_vec(),
        }),
        ResultCategory::InfraError => Some(SemanticQueryOutcome::NonCommittable {
            outcome: DiagnosticOutcome::InternalError,
            diagnostics: diags.to_vec(),
        }),
        ResultCategory::Success | ResultCategory::SafeReject | ResultCategory::Unsupported => None,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_semantic_query_snapshot(
    entry: PathBuf,
    revision: u64,
    snapshot_fingerprint: Fingerprint,
    status: SemanticQueryStatus,
    sources: BTreeMap<FileId, SourceIdentity>,
    probed_missing_paths: BTreeSet<PathBuf>,
    diagnostics: Vec<Diagnostic>,
    observations: Arc<RecordedObservations>,
    index: Arc<SemanticIndex>,
) -> Arc<SemanticQuerySnapshot> {
    let mut path_to_file = BTreeMap::new();
    for (&fid, src) in &sources {
        path_to_file.insert(src.path.clone(), fid);
    }
    Arc::new(SemanticQuerySnapshot {
        entry,
        revision,
        snapshot_fingerprint,
        status,
        sources,
        probed_missing_paths,
        diagnostics,
        path_to_file,
        observations,
        index,
    })
}

fn refresh_snapshot_metadata(
    snap: &SemanticQuerySnapshot,
    revision: u64,
    updated_versions: Option<&BTreeMap<PathBuf, Option<i32>>>,
    observations: Arc<RecordedObservations>,
) -> Arc<SemanticQuerySnapshot> {
    let mut sources = snap.sources.clone();
    if let Some(updated) = updated_versions {
        for src in sources.values_mut() {
            if let Some(ver) = updated.get(&src.path) {
                src.version = *ver;
            }
        }
    }
    let snap_fp =
        compute_diagnosis_snapshot_fp(&snap.entry, revision, &sources, &snap.probed_missing_paths);
    Arc::new(SemanticQuerySnapshot {
        entry: snap.entry.clone(),
        revision,
        snapshot_fingerprint: snap_fp,
        status: snap.status,
        sources,
        probed_missing_paths: snap.probed_missing_paths.clone(),
        diagnostics: snap.diagnostics.clone(),
        path_to_file: snap.path_to_file.clone(),
        observations,
        index: Arc::clone(&snap.index),
    })
}

impl CompilationSession {
    /// Returns execution counters recorded by the most recent
    /// [`Self::semantic_query_snapshot`] call (E7.5).
    pub fn last_semantic_query_stats(&self) -> SemanticQueryStats {
        self.last_semantic_query_stats
    }

    /// Returns cumulative execution counters across all [`Self::semantic_query_snapshot`]
    /// calls in this session (always all zeros for ordinary `compile_*`/`check`/`build`/`prove`).
    pub fn semantic_query_totals(&self) -> SemanticQueryStats {
        self.semantic_query_totals
    }

    /// Returns truthful frontend execution telemetry for the most recent
    /// `diagnose` or `semantic_query_snapshot` call (E7.6).
    pub fn last_frontend_stats(&self) -> SessionFrontendStats {
        self.last_frontend_stats
    }

    /// Returns cumulative truthful frontend execution telemetry across this session.
    pub fn session_frontend_totals(&self) -> SessionFrontendStats {
        self.session_frontend_totals
    }

    /// Evicts any cached semantic query snapshots for `(canon_entry, options)`
    /// across both `verify = false` and `verify = true` (E7.7: ensures a confirmed
    /// `ResourceLimit` in `diagnose` is never masked by a stale cached snapshot).
    pub(crate) fn evict_semantic_query_for_entry(
        &mut self,
        canon_entry: &Path,
        options: &CompileOptions,
    ) {
        let fast_fp = semantic_config_fingerprint(options, false);
        let verified_fp = semantic_config_fingerprint(options, true);
        self.semantic_query_cache.retain(|c| {
            !(c.entry == canon_entry && (c.options_fp == fast_fp || c.options_fp == verified_fp))
        });
    }

    /// Returns candidate previous [`SemanticIndex`] snapshots (ordered from most
    /// recent to oldest) from `semantic_query_cache` and verified `semantic_snapshots`
    /// for `(canon_entry, options)`.
    ///
    /// Callers MUST match `program_sigs_fp` before reusing any fragment (E7.9);
    /// incremental `diagnose` never calls this helper and instead binds strictly
    /// to its chosen verified `SemanticSnapshot` baseline.
    fn prev_semantic_indices_for_entry(
        &self,
        canon_entry: &Path,
        options: &CompileOptions,
    ) -> Vec<Arc<SemanticIndex>> {
        let fast_fp = semantic_config_fingerprint(options, false);
        let verified_fp = semantic_config_fingerprint(options, true);
        let entry_str = canon_entry.to_string_lossy();
        let scope_key = crate::semantic_cache::baseline_scope_key(
            entry_str.as_ref(),
            &options.target,
            &options.limits,
        );
        let mut out: Vec<Arc<SemanticIndex>> = Vec::new();
        for c in self.semantic_query_cache.iter().rev() {
            if c.entry == canon_entry
                && (c.options_fp == fast_fp || c.options_fp == verified_fp)
                && !out
                    .iter()
                    .any(|existing| Arc::ptr_eq(existing, &c.snapshot.index))
            {
                out.push(Arc::clone(&c.snapshot.index));
            }
        }
        for s in self.semantic_snapshots.iter().rev() {
            if s.scope_key == scope_key
                && let Some(idx) = s.semantic_index.as_ref()
                && !out.iter().any(|existing| Arc::ptr_eq(existing, idx))
            {
                out.push(Arc::clone(idx));
            }
        }
        out
    }

    /// Builds or incrementally reuses an opt-in [`SemanticQuerySnapshot`] over
    /// an immutable [`InputView`] snapshot (E7).
    ///
    /// - Reuses cached snapshots (including same-version snapshots seeded by
    ///   [`Self::diagnose`]) with zero re-parse/re-typecheck when every observed
    ///   path, canonicalization, directory, and file fingerprint still matches
    ///   `input` AND the full semantic configuration identity matches.
    /// - When source contents are identical and only buffer version numbers changed,
    ///   updates snapshot revision/version metadata while reusing `Arc<SemanticIndex>`
    ///   with zero re-parse or re-typecheck.
    /// - Tolerates recoverable parse and type errors (`SemanticQueryStatus::PartialWithErrors`)
    ///   while keeping cancellation, resource limits, and I/O errors strictly non-committable.
    /// - Never mutates or populates caches on cancelled or non-committable outcomes.
    pub fn semantic_query_snapshot(
        &mut self,
        entry: &Path,
        input: &dyn InputView,
        options: &SemanticQueryOptions,
    ) -> SemanticQueryOutcome {
        let mut stats = SemanticQueryStats::default();
        let mut fe_stats = SessionFrontendStats::default();
        let outcome =
            self.semantic_query_snapshot_inner(entry, input, options, &mut stats, &mut fe_stats);
        self.last_semantic_query_stats = stats;
        self.semantic_query_totals.add_assign(stats);
        self.last_frontend_stats = fe_stats;
        self.session_frontend_totals.add_assign(fe_stats);
        outcome
    }

    fn try_reuse_cached_query(
        &mut self,
        pos: usize,
        input: &dyn InputView,
        revision: u64,
        cancel: &zil_base::CancellationToken,
        stats: &mut SemanticQueryStats,
    ) -> Option<SemanticQueryOutcome> {
        let check = self.semantic_query_cache[pos]
            .observations
            .verify_for_cache_reuse_with_cancel(input, Some(cancel));
        if cancel.is_cancelled() {
            return Some(SemanticQueryOutcome::Cancelled);
        }
        match check {
            Ok(CacheReuseCheck::Cancelled) => Some(SemanticQueryOutcome::Cancelled),
            Ok(CacheReuseCheck::Exact) => {
                if let Some(mut hit) = self.semantic_query_cache.remove(pos) {
                    let out = if hit.snapshot.revision == revision {
                        Arc::clone(&hit.snapshot)
                    } else {
                        let updated = refresh_snapshot_metadata(
                            &hit.snapshot,
                            revision,
                            None,
                            Arc::clone(&hit.observations),
                        );
                        hit.snapshot = Arc::clone(&updated);
                        updated
                    };
                    self.semantic_query_cache.push_back(hit);
                    stats.cache_hits += 1;
                    return Some(SemanticQueryOutcome::Ready {
                        snapshot: out,
                        reused: true,
                    });
                }
                None
            }
            Ok(CacheReuseCheck::ContentMatchVersions(updated_versions)) => {
                if let Some(mut hit) = self.semantic_query_cache.remove(pos) {
                    let next_obs =
                        Arc::new(hit.observations.with_updated_versions(&updated_versions));
                    let updated = refresh_snapshot_metadata(
                        &hit.snapshot,
                        revision,
                        Some(&updated_versions),
                        Arc::clone(&next_obs),
                    );
                    hit.observations = next_obs;
                    hit.snapshot = Arc::clone(&updated);
                    self.semantic_query_cache.push_back(hit);
                    stats.cache_hits += 1;
                    return Some(SemanticQueryOutcome::Ready {
                        snapshot: updated,
                        reused: true,
                    });
                }
                None
            }
            Err(InputConsistencyError::Io(path, msg)) => {
                Some(SemanticQueryOutcome::NonCommittable {
                    outcome: DiagnosticOutcome::InternalError,
                    diagnostics: vec![InputConsistencyError::Io(path, msg).into_diagnostic()],
                })
            }
            Err(InputConsistencyError::ResourceLimit(path, msg)) => {
                Some(SemanticQueryOutcome::NonCommittable {
                    outcome: DiagnosticOutcome::ResourceLimit,
                    diagnostics: vec![
                        InputConsistencyError::ResourceLimit(path, msg).into_diagnostic(),
                    ],
                })
            }
            Err(InputConsistencyError::Drift(_)) => None,
        }
    }

    fn semantic_query_snapshot_inner(
        &mut self,
        entry: &Path,
        input: &dyn InputView,
        options: &SemanticQueryOptions,
        stats: &mut SemanticQueryStats,
        fe_stats: &mut SessionFrontendStats,
    ) -> SemanticQueryOutcome {
        const MAX_DRIFT_RETRIES: usize = 2;

        if options.compile.cancellation.is_cancelled() {
            return SemanticQueryOutcome::Cancelled;
        }

        let revision = input.revision();
        let options_fp = semantic_config_fingerprint(&options.compile, options.verify);
        let canon_entry_hint = input.canonicalize(entry);
        if options.compile.cancellation.is_cancelled() {
            return SemanticQueryOutcome::Cancelled;
        }

        // Fast-path cache lookup: validate ONLY the paths previously observed for
        // `(canon_entry_hint, options_fp)` against `input` with cancellation checks
        // before and after every underlying `InputView` observation.
        if self.capacity > 0
            && let Some(pos) = self
                .semantic_query_cache
                .iter()
                .position(|c| c.entry == canon_entry_hint && c.options_fp == options_fp)
            && let Some(outcome) = self.try_reuse_cached_query(
                pos,
                input,
                revision,
                &options.compile.cancellation,
                stats,
            )
        {
            return outcome;
        }

        // If `verify = true` missed, check if an identical `verify = false` entry is
        // already cached as `PartialWithErrors`: partial snapshots never run Layer-1
        // verification, so `verified` produces the exact same `PartialWithErrors` result.
        if self.capacity > 0 && options.verify {
            let fast_fp = semantic_config_fingerprint(&options.compile, false);
            if let Some(pos) = self.semantic_query_cache.iter().position(|c| {
                c.entry == canon_entry_hint
                    && c.options_fp == fast_fp
                    && c.snapshot.status == SemanticQueryStatus::PartialWithErrors
            }) && let Some(outcome) = self.try_reuse_cached_query(
                pos,
                input,
                revision,
                &options.compile.cancellation,
                stats,
            ) {
                return outcome;
            }
        }

        for attempt in 0..=MAX_DRIFT_RETRIES {
            if options.compile.cancellation.is_cancelled() {
                return SemanticQueryOutcome::Cancelled;
            }

            let recorded = RecordedInputView::new(input);
            let canon_entry = recorded.canonicalize(entry);
            if options.compile.cancellation.is_cancelled() {
                return SemanticQueryOutcome::Cancelled;
            }
            let mut sources: BTreeMap<FileId, SourceIdentity> = BTreeMap::new();
            let mut path_to_file: BTreeMap<PathBuf, FileId> = BTreeMap::new();
            let mut probed_missing_paths: BTreeSet<PathBuf> = BTreeSet::new();
            let mut diagnostics: Vec<Diagnostic> = Vec::new();
            let mut had_parse_error = false;

            let entry_src = match recorded
                .read_file(&canon_entry, options.compile.limits.max_source_bytes)
            {
                Ok(src) => {
                    if options.compile.cancellation.is_cancelled() {
                        return SemanticQueryOutcome::Cancelled;
                    }
                    src
                }
                Err(err) => {
                    if options.compile.cancellation.is_cancelled() {
                        return SemanticQueryOutcome::Cancelled;
                    }
                    match err {
                        InputError::Io(_) | InputError::ResourceLimit(_) => {
                            let diag = err.into_diagnostic(&canon_entry);
                            let outcome = DiagnosticOutcome::from_result_category(diag.category);
                            return SemanticQueryOutcome::NonCommittable {
                                outcome,
                                diagnostics: vec![diag],
                            };
                        }
                        InputError::NotFound => {
                            probed_missing_paths.insert(canon_entry.clone());
                        }
                        InputError::NotUtf8 => {}
                    }
                    match recorded
                        .verify_consistent_with_cancel(Some(&options.compile.cancellation))
                    {
                        Ok(true) => {}
                        Ok(false) => return SemanticQueryOutcome::Cancelled,
                        Err(InputConsistencyError::Drift(_)) if attempt < MAX_DRIFT_RETRIES => {
                            continue;
                        }
                        Err(ce) => {
                            let diag = ce.into_diagnostic();
                            return SemanticQueryOutcome::NonCommittable {
                                outcome: DiagnosticOutcome::from_result_category(diag.category),
                                diagnostics: vec![diag],
                            };
                        }
                    }
                    if options.compile.cancellation.is_cancelled() {
                        return SemanticQueryOutcome::Cancelled;
                    }
                    diagnostics.push(err.into_diagnostic(&canon_entry));
                    let snap_fp = compute_diagnosis_snapshot_fp(
                        &canon_entry,
                        revision,
                        &sources,
                        &probed_missing_paths,
                    );
                    let observations = Arc::new(recorded.observations());
                    let snapshot = Arc::new(SemanticQuerySnapshot {
                        entry: canon_entry.clone(),
                        revision,
                        snapshot_fingerprint: snap_fp,
                        status: SemanticQueryStatus::PartialWithErrors,
                        sources,
                        probed_missing_paths,
                        diagnostics,
                        path_to_file,
                        observations: Arc::clone(&observations),
                        index: Arc::new(SemanticIndex::default()),
                    });
                    self.store_semantic_query_cache(
                        canon_entry,
                        options_fp,
                        observations,
                        Arc::clone(&snapshot),
                    );
                    return SemanticQueryOutcome::Ready {
                        snapshot,
                        reused: false,
                    };
                }
            };

            let display_entry = canon_entry.to_string_lossy().into_owned();
            sources.insert(
                FileId(0),
                SourceIdentity {
                    file_id: FileId(0),
                    module_id: ModuleId(0),
                    logical_path: String::new(),
                    path: canon_entry.clone(),
                    display_path: display_entry.clone(),
                    origin: entry_src.origin,
                    version: entry_src.version,
                    fingerprint: entry_src.fingerprint,
                    text: Arc::clone(&entry_src.text),
                },
            );
            path_to_file.insert(canon_entry.clone(), FileId(0));

            let entry_unit = SourceUnit::new(
                FileId(0),
                ModuleId(0),
                display_entry,
                entry_src.text.as_ref().to_owned(),
            );
            let mut dummy_report = crate::CompileReport::new(&entry_unit);
            let entry_parsed = match self.parse_cached_with_spans(
                &entry_unit,
                &options.compile,
                &mut dummy_report,
                &mut |_| {},
            ) {
                Ok((ast, name_spans, executed)) => {
                    if executed {
                        stats.parse_runs += 1;
                        fe_stats.parse_name_span_runs += 1;
                    }
                    Some((ast, name_spans))
                }
                Err((diags, executed)) => {
                    if executed {
                        stats.parse_runs += 1;
                        fe_stats.parse_name_span_runs += 1;
                    }
                    if let Some(non_comm) =
                        classify_non_committable(&diags, &options.compile.cancellation)
                    {
                        return non_comm;
                    }
                    had_parse_error = true;
                    diagnostics.extend(diags);
                    // Opt-in best-effort parse recovery strictly for PartialWithErrors
                    // semantic snapshots (navigation/completion around trailing dots or
                    // unclosed EOF blocks). Never enters `parse_cache`, formal diagnostics,
                    // or `Verified`.
                    let (raw, recovered_spans) =
                        zil_syntax::parse_with_limits_and_name_spans_for_recovery(
                            &entry_unit,
                            &options.compile.limits,
                        );
                    stats.parse_runs += 1;
                    fe_stats.parse_name_span_runs += 1;
                    Some((Arc::new(raw.module), Arc::new(recovered_spans)))
                }
            };

            if options.compile.cancellation.is_cancelled() {
                return SemanticQueryOutcome::Cancelled;
            }

            let entry_dir = canon_entry
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));

            let mut loaded: Vec<LoadedSemanticModule> = Vec::new();
            let mut by_canonical: HashMap<CanonicalModuleKey, usize> = HashMap::new();
            let mut next_id = 1u32;

            if let Some((ast, name_spans)) = entry_parsed {
                loaded.push(LoadedSemanticModule {
                    logical_path: String::new(),
                    fs_path: Some(canon_entry.clone()),
                    file_id: FileId(0),
                    text: Arc::clone(&entry_src.text),
                    ast,
                    name_spans,
                    resolved_imports: Vec::new(),
                });
                by_canonical.insert(CanonicalModuleKey::File(canon_entry.clone()), 0);
            }

            let mut cursor = 0usize;
            let mut non_committable: Option<SemanticQueryOutcome> = None;
            while cursor < loaded.len() {
                if options.compile.cancellation.is_cancelled() {
                    return SemanticQueryOutcome::Cancelled;
                }
                let owner_idx = cursor;
                let raw_imports: Vec<(Vec<String>, String, zil_base::Span)> = loaded[owner_idx]
                    .ast
                    .items
                    .iter()
                    .filter_map(|item| match &item.kind {
                        zil_syntax::ast::ItemKind::Import(imp) => {
                            let alias = imp
                                .alias
                                .clone()
                                .or_else(|| imp.path.last().cloned())
                                .unwrap_or_default();
                            Some((imp.path.clone(), alias, item.span))
                        }
                        _ => None,
                    })
                    .collect();
                let importer_fs = loaded[owner_idx].fs_path.clone();
                cursor += 1;

                let mut resolved_edges = Vec::with_capacity(raw_imports.len());
                for (imp_path, alias, imp_span) in raw_imports {
                    if options.compile.cancellation.is_cancelled() {
                        return SemanticQueryOutcome::Cancelled;
                    }
                    if imp_path.len() == 2
                        && imp_path[0] == "std"
                        && (imp_path[1] == "meta" || imp_path[1] == "syntax")
                    {
                        continue;
                    }
                    let written_path = imp_path.join(".");
                    let resolved = match resolve_import_target(
                        &imp_path,
                        imp_span,
                        importer_fs.as_deref(),
                        Some(&entry_dir),
                        &options.compile,
                        &recorded,
                        &mut probed_missing_paths,
                    ) {
                        Ok(Some(r)) => r,
                        Ok(None) => continue,
                        Err(diag) => {
                            let outcome = DiagnosticOutcome::from_result_category(diag.category);
                            non_committable = Some(SemanticQueryOutcome::NonCommittable {
                                outcome,
                                diagnostics: vec![diag],
                            });
                            break;
                        }
                    };
                    if options.compile.cancellation.is_cancelled() {
                        return SemanticQueryOutcome::Cancelled;
                    }

                    let key = match &resolved {
                        ResolvedImportSource::Embedded { canonical_path, .. } => {
                            CanonicalModuleKey::Embedded(canonical_path.clone())
                        }
                        ResolvedImportSource::File(mod_file) => {
                            CanonicalModuleKey::File(recorded.canonicalize(mod_file))
                        }
                    };
                    if let Some(&existing_idx) = by_canonical.get(&key) {
                        resolved_edges.push(ResolvedImportEdge {
                            alias,
                            written_path,
                            target: existing_idx,
                        });
                        continue;
                    }

                    let (file_id, mod_id) = (FileId(next_id), ModuleId(next_id));
                    let (logical, unit, fs_path, origin, version, fp, text_arc) = match resolved {
                        ResolvedImportSource::Embedded {
                            canonical_path,
                            virtual_path,
                            text,
                        } => {
                            let u =
                                SourceUnit::new(file_id, mod_id, virtual_path, text.to_string());
                            let fp = u.fingerprint();
                            let t_arc: Arc<str> = Arc::from(u.text.as_str());
                            (
                                canonical_path,
                                u,
                                None,
                                SourceOrigin::EmbeddedStd,
                                None,
                                fp,
                                t_arc,
                            )
                        }
                        ResolvedImportSource::File(mod_file) => {
                            let canon = match &key {
                                CanonicalModuleKey::File(p) => p.clone(),
                                CanonicalModuleKey::Embedded(_) => recorded.canonicalize(&mod_file),
                            };
                            let src_data = match recorded
                                .read_file(&canon, options.compile.limits.max_source_bytes)
                            {
                                Ok(s) => {
                                    if options.compile.cancellation.is_cancelled() {
                                        return SemanticQueryOutcome::Cancelled;
                                    }
                                    s
                                }
                                Err(err) => {
                                    if options.compile.cancellation.is_cancelled() {
                                        return SemanticQueryOutcome::Cancelled;
                                    }
                                    let diag = err.clone().into_diagnostic(&canon);
                                    if matches!(
                                        err,
                                        InputError::Io(_) | InputError::ResourceLimit(_)
                                    ) {
                                        let outcome =
                                            DiagnosticOutcome::from_result_category(diag.category);
                                        non_committable =
                                            Some(SemanticQueryOutcome::NonCommittable {
                                                outcome,
                                                diagnostics: vec![diag],
                                            });
                                        break;
                                    }
                                    had_parse_error = true;
                                    diagnostics.push(diag);
                                    continue;
                                }
                            };
                            let logical = canonical_file_module_path(
                                &canon,
                                Some(&canon_entry),
                                Some(&entry_dir),
                                options.compile.project.as_deref(),
                                &imp_path,
                                &recorded,
                            );
                            let display = canon.to_string_lossy().into_owned();
                            let u = SourceUnit::new(
                                file_id,
                                mod_id,
                                display,
                                src_data.text.as_ref().to_owned(),
                            );
                            (
                                logical,
                                u,
                                Some(canon),
                                src_data.origin,
                                src_data.version,
                                src_data.fingerprint,
                                src_data.text,
                            )
                        }
                    };

                    next_id += 1;
                    let src_path = fs_path.clone().unwrap_or_else(|| PathBuf::from(&unit.path));
                    sources.insert(
                        file_id,
                        SourceIdentity {
                            file_id,
                            module_id: mod_id,
                            logical_path: logical.clone(),
                            path: src_path.clone(),
                            display_path: unit.path.clone(),
                            origin,
                            version,
                            fingerprint: fp,
                            text: Arc::clone(&text_arc),
                        },
                    );
                    path_to_file.insert(src_path, file_id);

                    match self.parse_cached_with_spans(
                        &unit,
                        &options.compile,
                        &mut dummy_report,
                        &mut |_| {},
                    ) {
                        Ok((ast, name_spans, executed)) => {
                            if executed {
                                stats.parse_runs += 1;
                                fe_stats.parse_name_span_runs += 1;
                            }
                            let idx = loaded.len();
                            by_canonical.insert(key, idx);
                            loaded.push(LoadedSemanticModule {
                                logical_path: logical,
                                fs_path,
                                file_id,
                                text: text_arc,
                                ast,
                                name_spans,
                                resolved_imports: Vec::new(),
                            });
                            resolved_edges.push(ResolvedImportEdge {
                                alias,
                                written_path,
                                target: idx,
                            });
                        }
                        Err((diags, executed)) => {
                            if executed {
                                stats.parse_runs += 1;
                                fe_stats.parse_name_span_runs += 1;
                            }
                            if let Some(nc) =
                                classify_non_committable(&diags, &options.compile.cancellation)
                            {
                                non_committable = Some(nc);
                                break;
                            }
                            had_parse_error = true;
                            diagnostics.extend(diags);
                            let (raw, recovered_spans) =
                                zil_syntax::parse_with_limits_and_name_spans_for_recovery(
                                    &unit,
                                    &options.compile.limits,
                                );
                            stats.parse_runs += 1;
                            fe_stats.parse_name_span_runs += 1;
                            let idx = loaded.len();
                            by_canonical.insert(key, idx);
                            loaded.push(LoadedSemanticModule {
                                logical_path: logical,
                                fs_path,
                                file_id,
                                text: text_arc,
                                ast: Arc::new(raw.module),
                                name_spans: Arc::new(recovered_spans),
                                resolved_imports: Vec::new(),
                            });
                            resolved_edges.push(ResolvedImportEdge {
                                alias,
                                written_path,
                                target: idx,
                            });
                        }
                    }
                }
                loaded[owner_idx].resolved_imports = resolved_edges;
                if non_committable.is_some() {
                    break;
                }
            }

            if let Some(nc) = non_committable {
                return nc;
            }

            if options.compile.cancellation.is_cancelled() {
                return SemanticQueryOutcome::Cancelled;
            }

            match recorded.verify_consistent_with_cancel(Some(&options.compile.cancellation)) {
                Ok(true) => {}
                Ok(false) => return SemanticQueryOutcome::Cancelled,
                Err(InputConsistencyError::Drift(_)) if attempt < MAX_DRIFT_RETRIES => {
                    continue;
                }
                Err(ce) => {
                    let diag = ce.into_diagnostic();
                    return SemanticQueryOutcome::NonCommittable {
                        outcome: DiagnosticOutcome::from_result_category(diag.category),
                        diagnostics: vec![diag],
                    };
                }
            }

            let sem_inputs: Vec<SemanticModuleInput<'_>> = loaded
                .iter()
                .map(|m| SemanticModuleInput {
                    path: m.logical_path.clone(),
                    file_id: m.file_id,
                    text: m.text.as_ref(),
                    ast: m.ast.as_ref(),
                    name_spans: m.name_spans.as_ref(),
                    resolved_imports: Some(m.resolved_imports.as_slice()),
                })
                .collect();

            let typeck_limits = zil_typeck::Limits {
                instances: options.compile.limits.max_functions,
                target: options
                    .compile
                    .target
                    .resolve()
                    .unwrap_or_else(|_| zil_typeck::Limits::default().target),
                ..zil_typeck::Limits::default()
            };
            let prev_indices = self.prev_semantic_indices_for_entry(&canon_entry, &options.compile);
            let prev_refs: Vec<&SemanticIndex> = prev_indices.iter().map(Arc::as_ref).collect();
            stats.typeck_runs += 1;
            let mut index = match semantic_index::build_semantic_index_with_prev_candidates(
                &sem_inputs,
                typeck_limits,
                &prev_refs,
                Some(&options.compile.cancellation),
            ) {
                Ok(idx) => {
                    stats.index_builds += 1;
                    fe_stats.tolerant_fn_infer_runs += idx.tolerant_inferred_fns;
                    fe_stats.index_builds += 1;
                    fe_stats.index_reused_fns += idx.reused_fn_fragments;
                    fe_stats.index_rebuilt_fns += idx.rebuilt_fn_fragments;
                    idx
                }
                Err(diags) => {
                    if let Some(nc) =
                        classify_non_committable(&diags, &options.compile.cancellation)
                    {
                        return nc;
                    }
                    return SemanticQueryOutcome::NonCommittable {
                        outcome: DiagnosticOutcome::InternalError,
                        diagnostics: diags,
                    };
                }
            };
            if let Some(nc) =
                classify_non_committable(&index.diagnostics, &options.compile.cancellation)
            {
                return nc;
            }
            diagnostics.extend(std::mem::take(&mut index.diagnostics));

            let mut status = if had_parse_error || !index.is_type_clean || loaded.is_empty() {
                SemanticQueryStatus::PartialWithErrors
            } else {
                SemanticQueryStatus::TypedUnverified
            };

            // Optionally upgrade clean type-checked snapshots via the real Layer-1
            // `zil-check` verifier without ever forging `VerifiedProgram`.
            if options.verify && status == SemanticQueryStatus::TypedUnverified {
                let verify_opts = CompileOptions {
                    stop_after: Stage::Verify,
                    output: None,
                    ..options.compile.clone()
                };
                let check_consistent = || {
                    recorded.verify_consistent()?;
                    Ok(Arc::new(recorded.observations()))
                };
                match self.prepare_verified_with_input(
                    &entry_unit,
                    Some(&entry_dir),
                    &verify_opts,
                    false,
                    &mut |_| {},
                    &recorded,
                    None,
                    Some(&check_consistent),
                ) {
                    FrontendResult::Ready { report, .. } => {
                        stats.verify_runs += report.verification_runs;
                        fe_stats.verify_runs += report.verification_runs;
                        status = SemanticQueryStatus::Verified;
                    }
                    FrontendResult::Stopped(rep) => {
                        stats.verify_runs += rep.verification_runs;
                        fe_stats.verify_runs += rep.verification_runs;
                        if rep.status == ResultCategory::Cancelled
                            || options.compile.cancellation.is_cancelled()
                        {
                            return SemanticQueryOutcome::Cancelled;
                        }
                        if rep.diagnostics.iter().any(|d| d.code == "E-INPUT-DRIFT") {
                            if attempt < MAX_DRIFT_RETRIES {
                                continue;
                            }
                            return SemanticQueryOutcome::NonCommittable {
                                outcome: DiagnosticOutcome::InternalError,
                                diagnostics: rep.diagnostics,
                            };
                        }
                        if matches!(
                            rep.status,
                            ResultCategory::ResourceLimit | ResultCategory::InfraError
                        ) {
                            return SemanticQueryOutcome::NonCommittable {
                                outcome: DiagnosticOutcome::from_result_category(rep.status),
                                diagnostics: rep.diagnostics,
                            };
                        }
                        // Safety rejection or unsupported profile: retain the full typed
                        // semantic index as `TypedUnverified` (NEVER `Verified`).
                        diagnostics.extend(rep.diagnostics);
                        status = SemanticQueryStatus::TypedUnverified;
                    }
                }
            }

            if options.compile.cancellation.is_cancelled() {
                return SemanticQueryOutcome::Cancelled;
            }

            // Final pre-commit input consistency + post-read cancellation check.
            // Any cancellation triggered by or during this final read MUST return
            // `Cancelled` and MUST NOT populate or mutate `semantic_query_cache`.
            match recorded.verify_consistent_with_cancel(Some(&options.compile.cancellation)) {
                Ok(true) => {}
                Ok(false) => return SemanticQueryOutcome::Cancelled,
                Err(InputConsistencyError::Drift(_)) if attempt < MAX_DRIFT_RETRIES => {
                    continue;
                }
                Err(ce) => {
                    let diag = ce.into_diagnostic();
                    return SemanticQueryOutcome::NonCommittable {
                        outcome: DiagnosticOutcome::from_result_category(diag.category),
                        diagnostics: vec![diag],
                    };
                }
            }
            if options.compile.cancellation.is_cancelled() {
                return SemanticQueryOutcome::Cancelled;
            }

            let snap_fp = compute_diagnosis_snapshot_fp(
                &canon_entry,
                revision,
                &sources,
                &probed_missing_paths,
            );
            let observations = Arc::new(recorded.observations());
            let snapshot = Arc::new(SemanticQuerySnapshot {
                entry: canon_entry.clone(),
                revision,
                snapshot_fingerprint: snap_fp,
                status,
                sources,
                probed_missing_paths,
                diagnostics,
                path_to_file,
                observations: Arc::clone(&observations),
                index: Arc::new(index),
            });
            self.store_semantic_query_cache(
                canon_entry,
                options_fp,
                observations,
                Arc::clone(&snapshot),
            );
            return SemanticQueryOutcome::Ready {
                snapshot,
                reused: false,
            };
        }

        unreachable!("semantic_query_snapshot retry loop always returns on final attempt")
    }

    /// Seeds `semantic_query_cache` directly from a committed `diagnose` run whose
    /// fresh typecheck already produced a clean or partial [`SemanticIndex`] (E7.4 / E10).
    /// Returns the seeded fast/partial snapshot so callers with an early-publication
    /// hook can forward it without rebuilding.
    /// Never called for cancelled, drifted, resource-limited, or failed-I/O runs.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn seed_semantic_query_from_diagnose(
        &mut self,
        canon_entry: &Path,
        revision: u64,
        snapshot_fingerprint: Fingerprint,
        options: &CompileOptions,
        observations: RecordedObservations,
        sources: &BTreeMap<FileId, SourceIdentity>,
        probed_missing_paths: &BTreeSet<PathBuf>,
        outcome: DiagnosticOutcome,
        verify_diagnostics: &[Diagnostic],
        index: Arc<SemanticIndex>,
    ) -> Option<Arc<SemanticQuerySnapshot>> {
        if self.capacity == 0 {
            return None;
        }
        let observations = Arc::new(observations);

        if !index.is_type_clean {
            if outcome != DiagnosticOutcome::SemanticReject {
                return None;
            }
            let fast_fp = semantic_config_fingerprint(options, false);
            let partial_snap = build_semantic_query_snapshot(
                canon_entry.to_path_buf(),
                revision,
                snapshot_fingerprint,
                SemanticQueryStatus::PartialWithErrors,
                sources.clone(),
                probed_missing_paths.clone(),
                index.diagnostics.clone(),
                Arc::clone(&observations),
                index,
            );
            self.store_semantic_query_cache(
                canon_entry.to_path_buf(),
                fast_fp,
                observations,
                Arc::clone(&partial_snap),
            );
            return Some(partial_snap);
        }

        // Seed `verify = false` (`SemanticQueryOptions::fast`) entry: status is always
        // `TypedUnverified` with empty diagnostics, matching a cold `Opt::fast` query.
        let fast_fp = semantic_config_fingerprint(options, false);
        let fast_snap = build_semantic_query_snapshot(
            canon_entry.to_path_buf(),
            revision,
            snapshot_fingerprint,
            SemanticQueryStatus::TypedUnverified,
            sources.clone(),
            probed_missing_paths.clone(),
            Vec::new(),
            Arc::clone(&observations),
            Arc::clone(&index),
        );
        self.store_semantic_query_cache(
            canon_entry.to_path_buf(),
            fast_fp,
            Arc::clone(&observations),
            Arc::clone(&fast_snap),
        );

        // If `diagnose` also ran Layer-1 verification, seed `verify = true` entry
        // with the exact verified / safety-rejected status and diagnostics.
        if options.stop_after >= Stage::Verify
            && matches!(
                outcome,
                DiagnosticOutcome::Success | DiagnosticOutcome::SemanticReject
            )
        {
            let verified_fp = semantic_config_fingerprint(options, true);
            let verified_status = if outcome == DiagnosticOutcome::Success {
                SemanticQueryStatus::Verified
            } else {
                SemanticQueryStatus::TypedUnverified
            };
            let verified_snap = build_semantic_query_snapshot(
                canon_entry.to_path_buf(),
                revision,
                snapshot_fingerprint,
                verified_status,
                sources.clone(),
                probed_missing_paths.clone(),
                if outcome == DiagnosticOutcome::Success {
                    Vec::new()
                } else {
                    verify_diagnostics.to_vec()
                },
                Arc::clone(&observations),
                index,
            );
            self.store_semantic_query_cache(
                canon_entry.to_path_buf(),
                verified_fp,
                observations,
                verified_snap,
            );
        }
        Some(fast_snap)
    }

    /// Evaluates semantic completion for `(target_file, byte_offset)` under project
    /// `entry` and unified [`InputView`] (E8-B).
    ///
    /// Reuses any valid cached [`SemanticQuerySnapshot`] for `(entry, options)` and
    /// never executes Layer-1 `zil-check` verification by default.
    pub fn complete_at(
        &mut self,
        entry: &Path,
        input: &dyn InputView,
        target_file: &Path,
        byte_offset: usize,
        options: &CompletionOptions,
    ) -> CompletionOutcome {
        if options.compile.cancellation.is_cancelled() {
            return CompletionOutcome::Cancelled;
        }
        let query_opts = SemanticQueryOptions::fast(options.compile.clone());
        match self.semantic_query_snapshot(entry, input, &query_opts) {
            SemanticQueryOutcome::Cancelled => CompletionOutcome::Cancelled,
            SemanticQueryOutcome::NonCommittable {
                outcome,
                diagnostics,
            } => CompletionOutcome::NonCommittable {
                outcome,
                diagnostics,
            },
            SemanticQueryOutcome::Ready { snapshot, reused } => {
                if options.compile.cancellation.is_cancelled() {
                    return CompletionOutcome::Cancelled;
                }
                let canon_target = input.canonicalize(target_file);
                if options.compile.cancellation.is_cancelled() {
                    return CompletionOutcome::Cancelled;
                }
                let Some(fid) = snapshot
                    .file_id_for_path(target_file)
                    .or_else(|| snapshot.file_id_for_path(&canon_target))
                else {
                    return CompletionOutcome::Unavailable {
                        snapshot,
                        reused_snapshot: reused,
                        reason: CompletionUnavailableReason::TargetFileNotInProject,
                    };
                };
                match snapshot.complete_at(fid, byte_offset, options.trigger, options.max_items) {
                    Ok(result) => {
                        if options.compile.cancellation.is_cancelled() {
                            return CompletionOutcome::Cancelled;
                        }
                        CompletionOutcome::Ready {
                            snapshot,
                            reused_snapshot: reused,
                            result,
                        }
                    }
                    Err(reason) => CompletionOutcome::Unavailable {
                        snapshot,
                        reused_snapshot: reused,
                        reason,
                    },
                }
            }
        }
    }

    fn store_semantic_query_cache(
        &mut self,
        entry: PathBuf,
        options_fp: Fingerprint,
        observations: Arc<RecordedObservations>,
        snapshot: Arc<SemanticQuerySnapshot>,
    ) {
        if self.capacity == 0 {
            return;
        }
        self.semantic_query_cache
            .retain(|c| !(c.entry == entry && c.options_fp == options_fp));
        let limit = self.capacity.clamp(1, 16);
        while self.semantic_query_cache.len() >= limit {
            self.semantic_query_cache.pop_front();
        }
        self.semantic_query_cache.push_back(CachedSemanticQuery {
            entry,
            options_fp,
            observations,
            snapshot,
        });
    }
}
