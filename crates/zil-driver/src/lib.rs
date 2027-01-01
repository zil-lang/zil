#![forbid(unsafe_code)]
#![allow(clippy::result_large_err)]
//! Single-pipeline ZIL compiler driver.
//!
//! Every source compilation runs through the sole verified pipeline:
//! `Syntax -> ct_original -> Typeck -> SourceFidelity -> Solve -> Check (VerifiedModule) -> Backend-LLVM`.
//! Session caching reuses only unverified parse snapshots; every verification
//! obtains a fresh `VerifiedModule` from `zil-check`.

pub mod body_pipeline;
pub mod compact_json;
pub mod input_view;
#[allow(dead_code)]
mod project_manifest;
#[cfg(feature = "formal")]
pub mod prove;
#[cfg(feature = "ide")]
pub mod refactor;
#[cfg(feature = "ide")]
mod refactor_formal;
mod safety_diag;
mod semantic_cache;
#[cfg(feature = "ide")]
pub mod semantic_query;
mod verified_program;

pub use body_pipeline::{BodyCompileError, build_body_source_native, verify_body_program};
pub use compact_json::{CompactJsonOptions, render_compact_json};
pub use input_view::{
    DiagnosticCoverage, DiagnosticOutcome, DiagnosticReport, FsInputView, InputError,
    InputFileState, InputSource, InputView, MemoizedInputView, OverlayEntry, OverlayInputView,
    SourceIdentity, SourceOrigin, normalize_input_path,
};
use input_view::{InputConsistencyError, RecordedInputView, RecordedObservations};
pub use project_manifest::ProjectManifest;
#[cfg(feature = "formal")]
pub use prove::{
    ProveCliOptions, ProveReport, prove_input_view, prove_input_view_report, prove_path,
    prove_source, prove_verified, prove_verified_with_cache,
};
#[cfg(feature = "ide")]
pub use refactor::{
    CodeActionPlan, FileReference, PrepareRenameResult, QuickFixApplicability, RefactorOutcome,
    ReferencesResult, RenamePlan, RenameRejectReason, VerifiedTextEdit,
    apply_verified_edits_to_text, code_actions_for_snapshot, is_zil_keyword,
    validate_new_identifier, verify_rename_plan,
};
#[cfg(feature = "ide")]
pub use semantic_query::{
    CompletionCandidate, CompletionOptions, CompletionOutcome, CompletionResult, CompletionTrigger,
    CompletionUnavailableReason, CompletionVisibility, DefinitionResult, GenericInstantiation,
    HoverResult, SemanticQueryOptions, SemanticQueryOutcome, SemanticQuerySnapshot,
    SemanticQueryStats, SemanticQueryStatus, SessionFrontendStats, SnapshotFreshness, SymbolId,
    SymbolKind, SymbolLocation, SymbolRecord, TypeQueryResult,
};
#[cfg(feature = "ide")]
pub use zil_typeck::semantic_index::{ReferenceKind, ResolvedSymbolTarget, SemanticReference};

/// Real-time execution phase of an active [`CompilationSession::diagnose`] run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ActiveVerifyPhase {
    Idle = 0,
    Frontend = 1,
    PostTypeck = 2,
    Layer1Verify = 3,
}

impl ActiveVerifyPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "none",
            Self::Frontend => "frontend",
            Self::PostTypeck => "post_typeck",
            Self::Layer1Verify => "layer1_verify",
        }
    }
}

/// Lock-free atomic phase tracker shared between a background `diagnose` worker
/// and foreground LSP telemetry.
#[derive(Clone, Debug, Default)]
pub struct VerifyPhaseTracker(Arc<std::sync::atomic::AtomicU8>);

impl VerifyPhaseTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&self, phase: ActiveVerifyPhase) {
        self.0
            .store(phase as u8, std::sync::atomic::Ordering::Release);
    }

    pub fn current(&self) -> ActiveVerifyPhase {
        match self.0.load(std::sync::atomic::Ordering::Acquire) {
            1 => ActiveVerifyPhase::Frontend,
            2 => ActiveVerifyPhase::PostTypeck,
            3 => ActiveVerifyPhase::Layer1Verify,
            _ => ActiveVerifyPhase::Idle,
        }
    }
}
pub use verified_program::{
    ContextKey, DeploymentResult, FrontendResult, SourceModuleSnapshot, SourceSnapshot,
    VerifiedProgram,
};
pub use zil_backend_llvm::{
    CodegenOptions, CodegenSummary, FunctionMerging, NativeBackend, Optimization, WasmBuildReceipt,
    WasmEntryBuildSpec, WindowsLinkOptions,
};
pub use zil_base::{AsyncCapacityReport, AsyncDeploymentPolicy, AsyncEntryLayout};
pub use zil_db::CancellationToken;
#[cfg(feature = "formal")]
pub use zil_prove::{
    BlockVisibility, CandidateEvidence, CandidateReleaseView, CompatJustification, CompatVerdict,
    FailureKind, ObligationStatus, ProofOrigin, ProofPolicy, ProofReuseStats, ProveMetrics,
    ProveModuleInput, ProveOptions, ProveVerdict, ProvedModule, PublicContractSummary,
    RELEASE_BASELINE_SCHEMA_VERSION, ReleaseBaseline, ReleaseReconciliation, ReleaseViolationKind,
    RequiredObligation, SessionProofCache, SmtSolver, StabilityAssumption, TrustLedger,
    VerificationLevel, check_public_compatibility, parse_proof_policy, reconcile_release_set,
    reconcile_release_set_with_reviewed_baseline, render_prove_cli_json, verify_baseline_unchanged,
};

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Instant;
use zil_backend_llvm::{BodyBuildErrorKind, BodyBuildOptions, build_verified_body};
use zil_base::{
    CompileResult, Diagnostic, FileId, Fingerprint, Limits, ModuleId, Phase, ResolvedTarget,
    ResultCategory, SourceUnit, Span, TargetProfile, json_string,
};
use zil_check::{
    CheckBudget, VerifiedEntryTable, VerifiedModule, check_async_deployment_for_entry,
    check_module_shared_for_target_with_cancel, check_wasm32_deployment,
    verify_entries_with_fidelity, verify_fidelity_shared_with_imports,
};
use zil_solve::{Budget as SolveBudget, CertCacheKey};
use zil_syntax::parse_with_limits;
#[cfg(feature = "ide")]
use zil_syntax::{SyntaxNameSpans, parse_with_limits_and_name_spans};
use zil_typeck::{Limits as TypeckLimits, ModuleInput, ResolvedImportEdge};

#[allow(dead_code)]
pub(crate) mod project {
    use super::*;

    pub(crate) fn valid_segment(s: &str) -> bool {
        let mut chars = s.chars();
        let Some(first) = chars.next() else {
            return false;
        };
        (first.is_ascii_alphabetic() || first == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    }

    pub(crate) fn resolve_file_module(
        root: &Path,
        logical: &[String],
        span: Span,
    ) -> CompileResult<PathBuf> {
        let mut ignored = BTreeSet::new();
        resolve_file_module_with_input(root, logical, span, &FsInputView, &mut ignored)
    }

    pub(crate) fn resolve_file_module_with_input(
        root: &Path,
        logical: &[String],
        span: Span,
        input: &dyn InputView,
        probed_missing: &mut BTreeSet<PathBuf>,
    ) -> CompileResult<PathBuf> {
        if logical.is_empty() || logical.iter().any(|seg| !valid_segment(seg)) {
            return Err(vec![Diagnostic::error(
                Phase::Driver,
                "E-IMPORT-PATH",
                Some(span),
                "invalid module import path",
            )]);
        }
        let mut path = root.to_path_buf();
        for seg in logical {
            path.push(seg);
        }
        let file = input.canonicalize(&path.with_extension("zil"));
        if input.file_state(&file).exists() {
            return Ok(file);
        }
        probed_missing.insert(file);

        let dir_path = input.canonicalize(&path);
        let mod_file = input.canonicalize(&path.join("mod.zil"));
        if input.is_dir(&dir_path) && input.file_state(&mod_file).exists() {
            return Ok(mod_file);
        }
        probed_missing.insert(mod_file);

        Err(vec![Diagnostic::error(
            Phase::Driver,
            "E-IMPORT-NOT-FOUND",
            Some(span),
            format!(
                "module `{}` not found under {}",
                logical.join("."),
                root.display()
            ),
        )])
    }
}

/// Explicit module import destinations keyed by the source module that imports.
pub type ScopedImports = BTreeMap<(ModuleId, Vec<String>), ModuleId>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    Parse,
    Core,
    Types,
    Analyze,
    Verify,
    Lower,
    Build,
}

impl Stage {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "parse" => Self::Parse,
            "core" | "expand" => Self::Core,
            "types" => Self::Types,
            "analyze" => Self::Analyze,
            "verify" => Self::Verify,
            "lower" => Self::Lower,
            "build" => Self::Build,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExecutionProfile {
    #[default]
    Native,
    Managed,
}

/// Locked syntax-provider registry placeholder (parsed & validated on demand).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyntaxLock {
    pub raw: String,
}

impl SyntaxLock {
    pub fn parse(text: &str) -> Result<Self, Vec<Diagnostic>> {
        if text.trim().is_empty() {
            return Err(vec![Diagnostic::error(
                Phase::Driver,
                "E-SYNTAX-LOCK",
                None,
                "syntax lock file is empty",
            )]);
        }
        Ok(Self {
            raw: text.to_string(),
        })
    }
}

#[derive(Clone, Debug)]
pub struct ProjectSources {
    pub entry: ModuleId,
    pub sources: Vec<SourceUnit>,
    pub paths: BTreeMap<Vec<String>, ModuleId>,
}

#[derive(Clone, Debug)]
pub struct CompileOptions {
    pub backend: NativeBackend,
    pub stop_after: Stage,
    pub emit_dir: Option<PathBuf>,
    pub output: Option<PathBuf>,
    pub entry: Option<String>,
    pub test_harness: bool,
    pub project: Option<Arc<ProjectManifest>>,
    #[doc(hidden)]
    pub scoped_imports: Option<Arc<ScopedImports>>,
    pub cache_dir: Option<PathBuf>,
    pub semantic_cache: Option<PathBuf>,
    pub object_cache: Option<PathBuf>,
    /// Best-effort soft byte budget for `object_cache` (`None` = unlimited; default 32 MiB).
    /// Active objects required by the current build are never evicted, so cache size may exceed
    /// the budget when the active working set itself is larger than the budget.
    pub object_cache_max_bytes: Option<u64>,
    pub clang: Option<PathBuf>,
    pub wasm_ld: Option<PathBuf>,
    pub extra_c_sources: Vec<PathBuf>,
    pub optimization: Optimization,
    pub closed_executable: bool,
    pub incremental_o2: bool,
    pub function_merging: FunctionMerging,
    pub codegen: CodegenOptions,
    pub windows: Option<WindowsLinkOptions>,
    pub target: TargetProfile,
    pub limits: Limits,
    pub max_expansion_bytes: usize,
    pub cancellation: CancellationToken,
    pub build_inputs: Fingerprint,
    pub syntax_lock: Option<SyntaxLock>,
    pub profile: ExecutionProfile,
    /// Independent bare-metal, no-heap, fallible-capacity, and static RAM upper-bound policy (`spec/async.md §10.3–§10.4`).
    pub async_policy: AsyncDeploymentPolicy,
}

impl Default for CompileOptions {
    fn default() -> Self {
        Self {
            backend: NativeBackend::default(),
            stop_after: Stage::Verify,
            emit_dir: None,
            output: None,
            entry: None,
            test_harness: false,
            project: None,
            scoped_imports: None,
            cache_dir: None,
            semantic_cache: None,
            object_cache: None,
            object_cache_max_bytes: Some(32 * 1024 * 1024),
            clang: None,
            wasm_ld: None,
            extra_c_sources: Vec::new(),
            optimization: Optimization::O0,
            closed_executable: false,
            incremental_o2: false,
            function_merging: FunctionMerging::Disabled,
            codegen: CodegenOptions::default(),
            windows: None,
            target: TargetProfile::host_llvm(),
            limits: Limits::default(),
            max_expansion_bytes: Limits::default().max_source_bytes,
            cancellation: CancellationToken::default(),
            build_inputs: Fingerprint::ZERO,
            syntax_lock: None,
            profile: ExecutionProfile::Native,
            async_policy: AsyncDeploymentPolicy::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueryDisposition {
    Executed,
    Reused,
}

impl QueryDisposition {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Executed => "executed",
            Self::Reused => "reused",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryEvent {
    pub phase: Phase,
    pub disposition: QueryDisposition,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiskCacheStatus {
    #[default]
    Disabled,
    Missing,
    Hit,
    Rebuilt,
}

impl DiskCacheStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Missing => "missing",
            Self::Hit => "hit",
            Self::Rebuilt => "rebuilt",
        }
    }
}

#[derive(Clone, Debug)]
pub struct CompileReport {
    pub status: ResultCategory,
    pub phase: Phase,
    pub diagnostics: Vec<Diagnostic>,
    pub warnings: Vec<Diagnostic>,
    pub artifacts: BTreeMap<String, PathBuf>,
    pub input_fingerprint: Fingerprint,
    pub seconds: f64,
    pub cache_hit: bool,
    pub commands: Vec<Vec<String>>,
    pub native_codegen: Option<CodegenSummary>,
    pub disk_cache: DiskCacheStatus,
    pub query_events: Vec<QueryEvent>,
    /// Number of terminal successful `zil_check::check_module` runs in this request.
    pub verification_runs: usize,
    /// Total number of `zil_check::check_module` invocations attempted (including rejected candidates).
    pub verification_attempts: usize,
    /// Number of cached or incremental candidates rejected before terminal acceptance.
    pub candidate_rejections: usize,
    /// Number of active async or target deployment policy checks executed.
    pub deployment_checks: usize,
    /// Number of full clean fallback rebuilds triggered after incremental/cached failure.
    pub full_fallback_rebuilds: usize,
    /// Number of Layer-2 formal prover calls invoked (always 0 for ordinary check/build).
    pub prover_calls: usize,
    /// Number of external SMT/Lean solver processes invoked (always 0 for ordinary check/build).
    pub external_solver_invocations: usize,
    pub reused_typeck_fns: usize,
    pub total_typeck_fns: usize,
    pub reused_cert_fns: usize,
    pub incremental_reuse: zil_typeck::IncrementalReuseStats,
    pub fallback_reason: Option<String>,
    pub source_files: BTreeMap<FileId, String>,
    /// Immutable source text snapshots captured at compile time exclusively for files
    /// referenced by diagnostics or warnings. Always empty on clean compiles.
    pub source_snapshots: BTreeMap<FileId, Arc<str>>,
    pub async_capacity_report: Option<AsyncCapacityReport>,
    pub wasm_receipt: Option<WasmBuildReceipt>,
}

impl CompileReport {
    fn new(source: &SourceUnit) -> Self {
        Self {
            status: ResultCategory::Success,
            phase: Phase::Parse,
            diagnostics: Vec::new(),
            warnings: Vec::new(),
            artifacts: BTreeMap::new(),
            input_fingerprint: source.fingerprint(),
            seconds: 0.0,
            cache_hit: false,
            commands: Vec::new(),
            native_codegen: None,
            disk_cache: DiskCacheStatus::Disabled,
            query_events: Vec::new(),
            verification_runs: 0,
            verification_attempts: 0,
            candidate_rejections: 0,
            deployment_checks: 0,
            full_fallback_rebuilds: 0,
            prover_calls: 0,
            external_solver_invocations: 0,
            reused_typeck_fns: 0,
            total_typeck_fns: 0,
            reused_cert_fns: 0,
            incremental_reuse: zil_typeck::IncrementalReuseStats::default(),
            fallback_reason: None,
            source_files: BTreeMap::from([(source.file_id, source.path.clone())]),
            source_snapshots: BTreeMap::new(),
            async_capacity_report: None,
            wasm_receipt: None,
        }
    }

    /// Returns the immutable source snapshot captured when diagnostics/warnings were produced.
    pub fn diagnostic_source(&self, file: FileId) -> Option<&str> {
        self.source_snapshots.get(&file).map(Arc::as_ref)
    }

    /// Captures immutable source text snapshots strictly for files referenced by
    /// diagnostics or warnings in this report. No-op on clean compiles.
    #[cold]
    #[inline(never)]
    pub fn attach_diagnostic_snapshots<'a>(
        &mut self,
        sources: impl IntoIterator<Item = (FileId, &'a str)>,
    ) {
        if self.diagnostics.is_empty() && self.warnings.is_empty() {
            return;
        }
        let mut needed: BTreeSet<FileId> = BTreeSet::new();
        for d in self.diagnostics.iter().chain(&self.warnings) {
            if let Some(sp) = d.span {
                needed.insert(sp.file);
            }
            for rel in &d.related {
                if let Some(sp) = rel.span {
                    needed.insert(sp.file);
                }
            }
            if let Some(det) = d.details.as_deref() {
                for sug in &det.suggestions {
                    for edit in &sug.edits {
                        needed.insert(edit.span.file);
                    }
                }
            }
        }
        if needed.is_empty() {
            return;
        }
        for (fid, text) in sources {
            if needed.contains(&fid) && !self.source_snapshots.contains_key(&fid) {
                self.source_snapshots.insert(fid, Arc::from(text));
            }
        }
    }

    pub fn to_json(&self) -> String {
        format!(
            "{{\"status\":{},\"phase\":{},\"diagnostics\":[{}],\"warnings\":[{}],\"artifacts\":{{{}}},\"input_fingerprint\":{},\"seconds\":{},\"cache_hit\":{},\"commands\":[{}],\"native_codegen\":{},\"disk_cache\":{},\"query_events\":[{}],\"verification_runs\":{},\"verification_attempts\":{},\"candidate_rejections\":{},\"deployment_checks\":{},\"full_fallback_rebuilds\":{},\"prover_calls\":{},\"external_solver_invocations\":{},\"reused_typeck_fns\":{},\"total_typeck_fns\":{},\"reused_cert_fns\":{},\"incremental_reuse\":{{\"eligible_roots\":{},\"candidate_roots\":{},\"committed_roots\":{},\"reinferred_roots\":{},\"rebuilt_instances\":{},\"remapped_instances\":{},\"missing_maps\":{}}},\"fallback_reason\":{},\"source_files\":{{{}}},\"async_capacity_report\":{},\"wasm_receipt\":{}}}",
            json_string(self.status.as_str()),
            json_string(self.phase.as_str()),
            self.diagnostics
                .iter()
                .map(Diagnostic::to_json)
                .collect::<Vec<_>>()
                .join(","),
            self.warnings
                .iter()
                .map(Diagnostic::to_json)
                .collect::<Vec<_>>()
                .join(","),
            self.artifacts
                .iter()
                .map(|(name, path)| format!(
                    "{}:{}",
                    json_string(name),
                    json_string(&path.to_string_lossy())
                ))
                .collect::<Vec<_>>()
                .join(","),
            json_string(&self.input_fingerprint.to_hex()),
            self.seconds,
            self.cache_hit,
            self.commands
                .iter()
                .map(|command| format!(
                    "[{}]",
                    command
                        .iter()
                        .map(|arg| json_string(arg))
                        .collect::<Vec<_>>()
                        .join(",")
                ))
                .collect::<Vec<_>>()
                .join(","),
            self.native_codegen
                .as_ref()
                .map_or_else(|| "null".into(), CodegenSummary::to_json),
            json_string(self.disk_cache.as_str()),
            self.query_events
                .iter()
                .map(|event| format!(
                    "{{\"phase\":{},\"disposition\":{}}}",
                    json_string(event.phase.as_str()),
                    json_string(event.disposition.as_str())
                ))
                .collect::<Vec<_>>()
                .join(","),
            self.verification_runs,
            self.verification_attempts,
            self.candidate_rejections,
            self.deployment_checks,
            self.full_fallback_rebuilds,
            self.prover_calls,
            self.external_solver_invocations,
            self.reused_typeck_fns,
            self.total_typeck_fns,
            self.reused_cert_fns,
            self.incremental_reuse.eligible_roots,
            self.incremental_reuse.candidate_roots,
            self.incremental_reuse.committed_roots,
            self.incremental_reuse.reinferred_roots,
            self.incremental_reuse.rebuilt_instances,
            self.incremental_reuse.remapped_instances,
            self.incremental_reuse.missing_maps,
            self.fallback_reason
                .as_deref()
                .map_or_else(|| "null".into(), json_string),
            self.source_files
                .iter()
                .map(|(file, path)| format!(
                    "{}:{}",
                    json_string(&file.0.to_string()),
                    json_string(path)
                ))
                .collect::<Vec<_>>()
                .join(","),
            self.async_capacity_report
                .as_ref()
                .map_or_else(|| "null".into(), AsyncCapacityReport::to_json),
            self.wasm_receipt
                .as_ref()
                .map_or_else(|| "null".into(), WasmBuildReceipt::to_json),
        )
    }
}

fn is_supported_test_value_type(module: &zil_ir::body::Module, ty: zil_ir::body::TyId) -> bool {
    match module.tys.get(ty) {
        Some(zil_ir::body::TyKind::Unit | zil_ir::body::TyKind::Never) => true,
        Some(zil_ir::body::TyKind::Tuple(items)) if items.is_empty() => true,
        Some(zil_ir::body::TyKind::Bool | zil_ir::body::TyKind::Int(_)) => true,
        _ => false,
    }
}

fn is_supported_test_return_type(module: &zil_ir::body::Module, ty: zil_ir::body::TyId) -> bool {
    let ok_ty = match module.tys.get(ty) {
        Some(zil_ir::body::TyKind::ErrorUnion { ok, .. }) => *ok,
        _ => ty,
    };
    is_supported_test_value_type(module, ok_ty)
}

fn apply_deployment_check(
    verified: &VerifiedModule,
    entries: &VerifiedEntryTable,
    resolved_target: ResolvedTarget,
    options: &CompileOptions,
    report: &mut CompileReport,
) -> Result<DeploymentResult, ()> {
    if resolved_target.is_wasm32() {
        report.deployment_checks += 1;
        let resolved = match entries.resolve_wasm_entry(options.entry.as_deref(), verified) {
            Ok(entry) => entry,
            Err(err) => {
                let category = if err.unsupported {
                    ResultCategory::Unsupported
                } else {
                    ResultCategory::SafeReject
                };
                report.phase = Phase::Verify;
                report.status = category;
                report.diagnostics.push(Diagnostic::new(
                    Phase::Verify,
                    category,
                    err.code,
                    err.message,
                    None,
                ));
                return Err(());
            }
        };
        match check_wasm32_deployment(verified, &resolved, &options.async_policy) {
            Ok(deployment) => {
                return Ok(DeploymentResult {
                    no_heap_async_storage: None,
                    capacity_report: None,
                    wasm_entry: Some(WasmEntryBuildSpec::from_deployment(deployment)),
                });
            }
            Err(violation) => {
                let category = if violation.code == "E-TARGET-MISMATCH"
                    || violation.code == "E-ENTRY-MODULE-MISMATCH"
                {
                    ResultCategory::SafeReject
                } else {
                    ResultCategory::Unsupported
                };
                report.phase = Phase::Verify;
                report.status = category;
                report.diagnostics.push(Diagnostic::new(
                    Phase::Verify,
                    category,
                    violation.code,
                    violation.message,
                    None,
                ));
                return Err(());
            }
        }
    }

    if options.test_harness {
        let wanted = options.entry.as_deref().unwrap_or("main");
        let candidate = entries
            .candidates()
            .iter()
            .find(|c| c.is_root && c.name == wanted && !c.is_generic)
            .or_else(|| {
                entries
                    .candidates()
                    .iter()
                    .find(|c| c.name == wanted && !c.is_generic)
            });
        let Some(candidate) = candidate else {
            report.phase = Phase::Driver;
            report.status = ResultCategory::SafeReject;
            report.diagnostics.push(Diagnostic::error(
                Phase::Driver,
                "E-TEST-SIGNATURE",
                None,
                format!("test function `{wanted}` was not found in compiled module"),
            ));
            return Err(());
        };
        let module = verified.module();
        let sig = &module.functions[candidate.fn_id.index()].sig;
        if !sig.params.is_empty() {
            report.phase = Phase::Types;
            report.status = ResultCategory::SafeReject;
            report.diagnostics.push(Diagnostic::error(
                Phase::Types,
                "E-TEST-SIGNATURE",
                Some(candidate.decl_span),
                format!("`#[test]` function `{wanted}` must take no parameters"),
            ));
            return Err(());
        }
        if !is_supported_test_return_type(module, sig.result) {
            report.phase = Phase::Types;
            report.status = ResultCategory::SafeReject;
            report.diagnostics.push(Diagnostic::error(
                Phase::Types,
                "E-TEST-SIGNATURE",
                Some(candidate.decl_span),
                format!(
                    "test function `{wanted}` has unsupported return type; `#[test]` functions must return `()`, `bool`, an integer, or `T!E` where `T` is `()`, `bool`, or an integer"
                ),
            ));
            return Err(());
        }
    }

    if !options.async_policy.is_active() {
        return Ok(DeploymentResult::default());
    }
    report.deployment_checks += 1;
    let entry_fn = entries.resolve_native_entry(options.entry.as_deref(), verified);
    match check_async_deployment_for_entry(verified.module(), &options.async_policy, entry_fn) {
        Ok(cap_report) => {
            let no_heap_storage = cap_report.no_heap_storage;
            let mut recorded_report = None;
            if options.async_policy.emit_capacity_report {
                if let Some(dir) = options.emit_dir.as_deref()
                    && fs::create_dir_all(dir).is_ok()
                {
                    let report_path = dir.join("async-capacity-report.json");
                    if fs::write(&report_path, cap_report.to_json()).is_ok() {
                        report
                            .artifacts
                            .insert("async_capacity_report".into(), report_path);
                    }
                }
                report.async_capacity_report = Some(cap_report.clone());
                recorded_report = Some(cap_report);
            }
            Ok(DeploymentResult {
                no_heap_async_storage: no_heap_storage,
                capacity_report: recorded_report,
                wasm_entry: None,
            })
        }
        Err(violation) => {
            report.phase = Phase::Verify;
            report.status = ResultCategory::SafeReject;
            report.diagnostics.push(Diagnostic::error(
                Phase::Verify,
                violation.code,
                None,
                violation.message,
            ));
            Err(())
        }
    }
}

struct SemanticSnapshot {
    key: Fingerprint,
    scope_key: Fingerprint,
    dep_records: Arc<[zil_typeck::ModuleDepRecord]>,
    module: Arc<zil_ir::body::Module>,
    source_map: Arc<zil_ir::body::SourceMap>,
    cert: Arc<zil_ir::body::Certificate>,
    observed_baseline: Option<Arc<zil_typeck::ObservedBaseline>>,
    #[cfg(feature = "ide")]
    semantic_index: Option<Arc<zil_typeck::semantic_index::SemanticIndex>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ParseCacheKey {
    text_fp: Fingerprint,
    file_id: FileId,
    module_id: ModuleId,
    max_source_bytes: usize,
    max_tokens: usize,
    max_nodes: usize,
    max_call_depth: usize,
}

impl ParseCacheKey {
    fn from_source(source: &SourceUnit, limits: &zil_base::Limits) -> Self {
        Self {
            text_fp: source.fingerprint(),
            file_id: source.file_id,
            module_id: source.module_id,
            max_source_bytes: limits.max_source_bytes,
            max_tokens: limits.max_tokens,
            max_nodes: limits.max_nodes,
            max_call_depth: limits.max_call_depth,
        }
    }
}

#[cfg(feature = "ide")]
type ParseCacheEntry = Result<
    (
        Arc<zil_syntax::ast::Module>,
        Vec<Diagnostic>,
        Option<Arc<SyntaxNameSpans>>,
    ),
    Vec<Diagnostic>,
>;

#[cfg(not(feature = "ide"))]
type ParseCacheEntry = Result<(Arc<zil_syntax::ast::Module>, Vec<Diagnostic>), Vec<Diagnostic>>;

#[cfg(feature = "ide")]
type ParsedWithSpans =
    Result<(Arc<zil_syntax::ast::Module>, Arc<SyntaxNameSpans>, bool), (Vec<Diagnostic>, bool)>;

/// Bounded in-memory session caching parse snapshots (keyed by source content,
/// `FileId`, `ModuleId`, and all parser limits) and trusted-local semantic /
/// certificate candidates. Fresh verification (`verify_ct_original_definitions`,
/// `check_fidelity`, and `check_module`, `verification_runs == 1`) always runs.
pub struct CompilationSession {
    capacity: usize,
    parse_cache: HashMap<ParseCacheKey, ParseCacheEntry>,
    parse_order: VecDeque<ParseCacheKey>,
    semantic_snapshots: VecDeque<SemanticSnapshot>,
    fn_cert_cache: RwLock<HashMap<CertCacheKey, zil_ir::body::FunctionCertificate>>,
    module_export_fp_cache: zil_typeck::ModuleExportFpCache,
    observed_graph: zil_db::ObservedGraph<Fingerprint>,
    /// `(inc_scope_key, baseline)` currently reflected by `observed_graph`.
    last_published_baseline: Option<(Fingerprint, Arc<zil_typeck::ObservedBaseline>)>,
    /// Optional Layer-2 in-memory incremental proof cache; NEVER touched by
    /// ordinary `compile_*` / `check` / `build` / `prepare_verified*` calls.
    #[cfg(feature = "formal")]
    proof_cache: Arc<zil_prove::SessionProofCache>,
    /// Opt-in E7 semantic query snapshot cache; NEVER allocated or touched by
    /// ordinary `compile_*`, `check`, `build`, or `prove` calls.
    #[cfg(feature = "ide")]
    semantic_query_cache: VecDeque<semantic_query::CachedSemanticQuery>,
    /// E7.5 execution counters for the most recent `semantic_query_snapshot` call.
    #[cfg(feature = "ide")]
    last_semantic_query_stats: semantic_query::SemanticQueryStats,
    /// E7.5 cumulative counters across all `semantic_query_snapshot` calls in this session.
    #[cfg(feature = "ide")]
    semantic_query_totals: semantic_query::SemanticQueryStats,
    /// E7.6 truthful frontend counters for the most recent `diagnose` or `semantic_query_snapshot`.
    #[cfg(feature = "ide")]
    last_frontend_stats: semantic_query::SessionFrontendStats,
    /// E7.6 cumulative frontend counters across this session.
    #[cfg(feature = "ide")]
    session_frontend_totals: semantic_query::SessionFrontendStats,
}

impl Default for CompilationSession {
    fn default() -> Self {
        Self::with_capacity(32)
    }
}

impl CompilationSession {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            parse_cache: HashMap::new(),
            parse_order: VecDeque::new(),
            semantic_snapshots: VecDeque::new(),
            fn_cert_cache: RwLock::new(HashMap::new()),
            module_export_fp_cache: zil_typeck::ModuleExportFpCache::default(),
            observed_graph: zil_db::ObservedGraph::new(),
            last_published_baseline: None,
            #[cfg(feature = "formal")]
            proof_cache: Arc::new(zil_prove::SessionProofCache::new()),
            #[cfg(feature = "ide")]
            semantic_query_cache: VecDeque::new(),
            #[cfg(feature = "ide")]
            last_semantic_query_stats: semantic_query::SemanticQueryStats::default(),
            #[cfg(feature = "ide")]
            semantic_query_totals: semantic_query::SemanticQueryStats::default(),
            #[cfg(feature = "ide")]
            last_frontend_stats: semantic_query::SessionFrontendStats::default(),
            #[cfg(feature = "ide")]
            session_frontend_totals: semantic_query::SessionFrontendStats::default(),
        }
    }

    /// Ephemeral one-shot session (`capacity = 0`) that skips retaining parsed
    /// ASTs and in-RAM semantic snapshots after compilation returns.
    fn ephemeral() -> Self {
        Self {
            capacity: 0,
            parse_cache: HashMap::new(),
            parse_order: VecDeque::new(),
            semantic_snapshots: VecDeque::new(),
            fn_cert_cache: RwLock::new(HashMap::new()),
            module_export_fp_cache: zil_typeck::ModuleExportFpCache::default(),
            observed_graph: zil_db::ObservedGraph::new(),
            last_published_baseline: None,
            #[cfg(feature = "formal")]
            proof_cache: Arc::new(zil_prove::SessionProofCache::new()),
            #[cfg(feature = "ide")]
            semantic_query_cache: VecDeque::new(),
            #[cfg(feature = "ide")]
            last_semantic_query_stats: semantic_query::SemanticQueryStats::default(),
            #[cfg(feature = "ide")]
            semantic_query_totals: semantic_query::SemanticQueryStats::default(),
            #[cfg(feature = "ide")]
            last_frontend_stats: semantic_query::SessionFrontendStats::default(),
            #[cfg(feature = "ide")]
            session_frontend_totals: semantic_query::SessionFrontendStats::default(),
        }
    }

    fn reset_observed_graph(&mut self) {
        self.observed_graph = zil_db::ObservedGraph::new();
        self.last_published_baseline = None;
    }

    fn mark_observed_graph_unavailable(&mut self) {
        self.observed_graph.mark_unavailable();
        self.last_published_baseline = None;
    }

    fn sync_observed_graph_now(
        &mut self,
        scope_key: Fingerprint,
        snapshot_key: Fingerprint,
        curr: Arc<zil_typeck::ObservedBaseline>,
    ) {
        let prev = if self.observed_graph.is_available() {
            self.last_published_baseline
                .as_ref()
                .filter(|(sk, _)| *sk == scope_key)
                .map(|(_, o)| Arc::clone(o))
        } else {
            None
        };
        sync_observed_graph(
            &mut self.observed_graph,
            scope_key,
            snapshot_key,
            prev.as_deref(),
            &curr,
        );
        self.last_published_baseline = Some((scope_key, curr));
    }

    pub fn clear(&mut self) {
        self.parse_cache.clear();
        self.parse_order.clear();
        self.semantic_snapshots.clear();
        #[cfg(feature = "ide")]
        self.semantic_query_cache.clear();
        self.module_export_fp_cache.clear();
        self.reset_observed_graph();
        #[cfg(feature = "formal")]
        {
            self.proof_cache = Arc::new(zil_prove::SessionProofCache::new());
        }
        if let Ok(mut guard) = self.fn_cert_cache.write() {
            guard.clear();
        }
    }

    /// Purges all session incremental state (certificate cache, observed dependency
    /// graph, in-RAM semantic snapshots, proof cache, and optional disk cache files)
    /// for a rejected or poisoned candidate fail-closed.
    fn purge_incremental_state(
        &mut self,
        program_sem_key: Option<Fingerprint>,
        inc_scope_key: Fingerprint,
        semantic_cache_dir: Option<&Path>,
    ) {
        if let Ok(mut guard) = self.fn_cert_cache.write() {
            guard.clear();
        }
        self.module_export_fp_cache.clear();
        self.mark_observed_graph_unavailable();
        #[cfg(feature = "formal")]
        {
            self.proof_cache = Arc::new(zil_prove::SessionProofCache::new());
        }
        self.semantic_snapshots.retain(|s| {
            s.scope_key != inc_scope_key && program_sem_key.is_none_or(|pk| s.key != pk)
        });
        if let Some(dir) = semantic_cache_dir {
            if let Some(pk) = program_sem_key {
                semantic_cache::remove_disk_semantic_candidate(dir, pk);
            }
            semantic_cache::remove_disk_incremental_baseline(dir, inc_scope_key);
        }
    }

    /// Read-only view of the session's observed-dependency query graph (`verified_at`,
    /// per-dimension `changed_at`, reverse dependency index, and tombstones).
    pub fn observed_graph(&self) -> &zil_db::ObservedGraph<Fingerprint> {
        &self.observed_graph
    }

    /// Session-scoped in-memory Layer-2 proof reuse cache.
    #[cfg(feature = "formal")]
    pub fn proof_cache(&self) -> &Arc<zil_prove::SessionProofCache> {
        &self.proof_cache
    }

    /// Runs Layer-1 safety verification (reusing this session's Layer-1 parse,
    /// observed-dependency, and certificate caches) followed by Layer-2 incremental
    /// formal verification (`zil prove`) on a filesystem `.zil` entrypoint.
    #[cfg(feature = "formal")]
    pub fn prove_path(&mut self, path: &Path, options: &ProveCliOptions) -> ProveReport {
        self.prove_input_view(path, &FsInputView, options)
    }

    /// Runs Layer-1 + Layer-2 incremental formal verification exclusively through `input`
    /// (reading `.zil` entry/imports AND sibling `.zilp` sidecars — including unsaved editor
    /// overlays and deleted sidecars — from the same immutable snapshot) while reusing this
    /// session's Layer-1 and Layer-2 proof caches.
    #[cfg(feature = "formal")]
    pub fn prove_input_view(
        &mut self,
        entry_path: &Path,
        input: &dyn InputView,
        options: &ProveCliOptions,
    ) -> ProveReport {
        let telemetry = zil_base::telemetry::InvocationScope::begin();
        let start = Instant::now();
        let mut compile_opts = options.compile.clone();
        compile_opts.stop_after = Stage::Verify;
        let mut prove_cli = options.clone();
        if let Some(tok) = &prove_cli.prove.cancellation {
            compile_opts.cancellation = tok.clone();
        } else {
            prove_cli.prove.cancellation = Some(compile_opts.cancellation.clone());
        }
        prove_cli.compile = compile_opts.clone();
        let mod_name = entry_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("main")
            .to_owned();
        let mut res = match self.prepare_verified_input_view(entry_path, input, &compile_opts, true)
        {
            FrontendResult::Stopped(report) => ProveReport {
                proved: None,
                diagnostics: report.diagnostics,
                phase: report.phase,
                status: report.status,
                seconds: start.elapsed().as_secs_f64(),
                sidecar_files: Vec::new(),
                observed_inputs: BTreeMap::new(),
                verification_runs: report.verification_runs,
                prover_calls: report.prover_calls,
                external_solver_invocations: report.external_solver_invocations,
            },
            FrontendResult::Ready { program, report } => {
                let mut res =
                    self.prove_verified_with_input(&mod_name, &program, None, &prove_cli, input);
                res.verification_runs = report.verification_runs;
                res.seconds = start.elapsed().as_secs_f64();
                res
            }
        };
        let counts = telemetry.elapsed();
        res.prover_calls = counts.prover_calls;
        res.external_solver_invocations = counts.external_solver_invocations;
        res
    }

    /// Runs Layer-1 safety verification followed by Layer-2 incremental formal
    /// verification on an in-memory `.zil` source string plus optional inline
    /// `.zilp` sidecar text, reusing this session's Layer-1 and Layer-2 caches.
    #[cfg(feature = "formal")]
    pub fn prove_source(
        &mut self,
        module_name: &str,
        source_text: &str,
        sidecar_text: Option<&str>,
        options: &ProveCliOptions,
    ) -> ProveReport {
        let telemetry = zil_base::telemetry::InvocationScope::begin();
        let start = Instant::now();
        let mut compile_opts = options.compile.clone();
        compile_opts.stop_after = Stage::Verify;
        let unit = SourceUnit::new(
            FileId(0),
            ModuleId(0),
            format!("{module_name}.zil"),
            source_text.to_owned(),
        );
        let mut res = match self.prepare_verified_source_with_observer(
            &unit,
            &compile_opts,
            true,
            &mut |_| {},
        ) {
            FrontendResult::Stopped(report) => ProveReport {
                proved: None,
                diagnostics: report.diagnostics,
                phase: report.phase,
                status: report.status,
                seconds: start.elapsed().as_secs_f64(),
                sidecar_files: Vec::new(),
                observed_inputs: BTreeMap::new(),
                verification_runs: report.verification_runs,
                prover_calls: report.prover_calls,
                external_solver_invocations: report.external_solver_invocations,
            },
            FrontendResult::Ready { program, report } => {
                let mut res = self.prove_verified(module_name, &program, sidecar_text, options);
                res.verification_runs = report.verification_runs;
                res.seconds = start.elapsed().as_secs_f64();
                res
            }
        };
        let counts = telemetry.elapsed();
        res.prover_calls = counts.prover_calls;
        res.external_solver_invocations = counts.external_solver_invocations;
        res
    }

    /// Runs Layer-2 incremental formal verification directly on an already-prepared
    /// Layer-1 [`VerifiedProgram`] using this session's proof reuse cache (plus
    /// optional cross-process `--proof-cache <DIR>`) and publishes observed proof
    /// goals into `self.observed_graph` ONLY when the graph is valid and bound to
    /// `program.snapshot_key()`.
    #[cfg(feature = "formal")]
    pub fn prove_verified(
        &mut self,
        module_name: &str,
        program: &VerifiedProgram,
        inline_sidecar: Option<&str>,
        options: &ProveCliOptions,
    ) -> ProveReport {
        self.prove_verified_with_input(module_name, program, inline_sidecar, options, &FsInputView)
    }

    #[cfg(feature = "formal")]
    fn prove_verified_with_input(
        &mut self,
        module_name: &str,
        program: &VerifiedProgram,
        inline_sidecar: Option<&str>,
        options: &ProveCliOptions,
        input: &dyn InputView,
    ) -> ProveReport {
        let max_bytes = options.compile.limits.max_source_bytes;
        let report = if let Some(dir) = &options.proof_cache_dir {
            let layered = prove::DiskProofReuseCache::new(Some(Arc::clone(&self.proof_cache)), dir);
            prove::prove_verified_with_cache_and_input(
                module_name,
                program,
                inline_sidecar,
                &options.prove,
                Some(&layered),
                input,
                max_bytes,
            )
        } else {
            prove::prove_verified_with_cache_and_input(
                module_name,
                program,
                inline_sidecar,
                &options.prove,
                Some(&*self.proof_cache),
                input,
                max_bytes,
            )
        };

        if report.proved.is_none() {
            zil_prove::ProofReuseCache::put_module_goals(
                &*self.proof_cache,
                module_name,
                Vec::new(),
            );
        }

        if self.observed_graph.is_valid_for(program.snapshot_key()) {
            let scope_key = self
                .last_published_baseline
                .as_ref()
                .map(|(sk, _)| *sk)
                .unwrap_or_else(|| program.snapshot_key());
            let observed_goals = report
                .proved
                .as_ref()
                .map(|p| p.observed_goals.as_slice())
                .unwrap_or(&[]);
            prove::sync_observed_proof_goals(
                &mut self.observed_graph,
                program.snapshot_key(),
                scope_key,
                module_name,
                observed_goals,
            );
        }

        report
    }

    pub fn cached_query_count(&self) -> usize {
        self.parse_cache.len()
    }

    pub fn active_query_count(&self) -> usize {
        0
    }

    fn insert_parse_cache(&mut self, key: ParseCacheKey, value: ParseCacheEntry) {
        if self.capacity == 0 {
            return;
        }
        if let std::collections::hash_map::Entry::Occupied(mut e) = self.parse_cache.entry(key) {
            let _ = e.insert(value);
            return;
        }
        while self.parse_cache.len() >= self.capacity {
            if let Some(oldest) = self.parse_order.pop_front() {
                self.parse_cache.remove(&oldest);
            } else {
                self.parse_cache.clear();
                break;
            }
        }
        self.parse_cache.insert(key, value);
        self.parse_order.push_back(key);
    }

    #[allow(clippy::too_many_arguments)]
    fn store_semantic_snapshot(
        &mut self,
        key: Fingerprint,
        scope_key: Fingerprint,
        dep_records: Arc<[zil_typeck::ModuleDepRecord]>,
        module: Arc<zil_ir::body::Module>,
        source_map: Arc<zil_ir::body::SourceMap>,
        cert: Arc<zil_ir::body::Certificate>,
        observed_baseline: Option<Arc<zil_typeck::ObservedBaseline>>,
        #[cfg(feature = "ide")] semantic_index: Option<
            Arc<zil_typeck::semantic_index::SemanticIndex>,
        >,
    ) {
        self.semantic_snapshots.retain(|s| s.key != key);
        while self.semantic_snapshots.len() >= 4 {
            self.semantic_snapshots.pop_front();
        }
        self.semantic_snapshots.push_back(SemanticSnapshot {
            key,
            scope_key,
            dep_records,
            module,
            source_map,
            cert,
            observed_baseline,
            #[cfg(feature = "ide")]
            semantic_index,
        });
    }

    pub fn compile_path(&mut self, path: &Path, options: &CompileOptions) -> CompileReport {
        let telemetry = zil_base::telemetry::InvocationScope::begin();
        let entry = match read_source_unit(path, FileId(0), ModuleId(0), &options.limits) {
            Ok(source) => source,
            Err(diag) => {
                let counts = telemetry.elapsed();
                return CompileReport {
                    status: diag.category,
                    phase: diag.phase,
                    diagnostics: vec![diag],
                    warnings: Vec::new(),
                    artifacts: BTreeMap::new(),
                    input_fingerprint: Fingerprint::ZERO,
                    seconds: 0.0,
                    cache_hit: false,
                    commands: Vec::new(),
                    native_codegen: None,
                    disk_cache: DiskCacheStatus::Disabled,
                    query_events: Vec::new(),
                    verification_runs: 0,
                    verification_attempts: 0,
                    candidate_rejections: 0,
                    deployment_checks: 0,
                    full_fallback_rebuilds: 0,
                    prover_calls: counts.prover_calls,
                    external_solver_invocations: counts.external_solver_invocations,
                    reused_typeck_fns: 0,
                    total_typeck_fns: 0,
                    reused_cert_fns: 0,
                    incremental_reuse: zil_typeck::IncrementalReuseStats::default(),
                    fallback_reason: None,
                    source_files: BTreeMap::from([(
                        FileId(0),
                        path.to_string_lossy().into_owned(),
                    )]),
                    source_snapshots: BTreeMap::new(),
                    async_capacity_report: None,
                    wasm_receipt: None,
                };
            }
        };
        let entry_dir = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        self.compile_units_with_observer(&entry, Some(&entry_dir), options, &mut |_| {})
    }

    /// Runs the shared Layer-1 verified frontend from a filesystem path.
    ///
    /// Pass `retain_sources = true` when the downstream consumer (such as Layer-2
    /// `prove`) requires the frozen unstripped source snapshot and `SourceMap`
    /// bound to the same `VerifiedModule`.
    pub fn prepare_verified_path(
        &mut self,
        path: &Path,
        options: &CompileOptions,
        retain_sources: bool,
    ) -> FrontendResult {
        let telemetry = zil_base::telemetry::InvocationScope::begin();
        let entry = match read_source_unit(path, FileId(0), ModuleId(0), &options.limits) {
            Ok(source) => source,
            Err(diag) => {
                let counts = telemetry.elapsed();
                return FrontendResult::Stopped(CompileReport {
                    status: diag.category,
                    phase: diag.phase,
                    diagnostics: vec![diag],
                    warnings: Vec::new(),
                    artifacts: BTreeMap::new(),
                    input_fingerprint: Fingerprint::ZERO,
                    seconds: 0.0,
                    cache_hit: false,
                    commands: Vec::new(),
                    native_codegen: None,
                    disk_cache: DiskCacheStatus::Disabled,
                    query_events: Vec::new(),
                    verification_runs: 0,
                    verification_attempts: 0,
                    candidate_rejections: 0,
                    deployment_checks: 0,
                    full_fallback_rebuilds: 0,
                    prover_calls: counts.prover_calls,
                    external_solver_invocations: counts.external_solver_invocations,
                    reused_typeck_fns: 0,
                    total_typeck_fns: 0,
                    reused_cert_fns: 0,
                    incremental_reuse: zil_typeck::IncrementalReuseStats::default(),
                    fallback_reason: None,
                    source_files: BTreeMap::from([(
                        FileId(0),
                        path.to_string_lossy().into_owned(),
                    )]),
                    source_snapshots: BTreeMap::new(),
                    async_capacity_report: None,
                    wasm_receipt: None,
                });
            }
        };
        let entry_dir = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        self.prepare_verified(
            &entry,
            Some(&entry_dir),
            options,
            retain_sources,
            &mut |_| {},
        )
    }

    /// Runs the shared Layer-1 verified frontend reading entry and all transitive imports
    /// exclusively through `input: &dyn InputView`.
    #[cfg(feature = "formal")]
    pub(crate) fn prepare_verified_input_view(
        &mut self,
        path: &Path,
        input: &dyn InputView,
        options: &CompileOptions,
        retain_sources: bool,
    ) -> FrontendResult {
        let telemetry = zil_base::telemetry::InvocationScope::begin();
        let canon = input.canonicalize(path);
        let entry_src = match input.read_file(&canon, options.limits.max_source_bytes) {
            Ok(src) => src,
            Err(err) => {
                let diag = err.into_diagnostic(&canon);
                let counts = telemetry.elapsed();
                return FrontendResult::Stopped(CompileReport {
                    status: diag.category,
                    phase: diag.phase,
                    diagnostics: vec![diag],
                    warnings: Vec::new(),
                    artifacts: BTreeMap::new(),
                    input_fingerprint: Fingerprint::ZERO,
                    seconds: 0.0,
                    cache_hit: false,
                    commands: Vec::new(),
                    native_codegen: None,
                    disk_cache: DiskCacheStatus::Disabled,
                    query_events: Vec::new(),
                    verification_runs: 0,
                    verification_attempts: 0,
                    candidate_rejections: 0,
                    deployment_checks: 0,
                    full_fallback_rebuilds: 0,
                    prover_calls: counts.prover_calls,
                    external_solver_invocations: counts.external_solver_invocations,
                    reused_typeck_fns: 0,
                    total_typeck_fns: 0,
                    reused_cert_fns: 0,
                    incremental_reuse: zil_typeck::IncrementalReuseStats::default(),
                    fallback_reason: None,
                    source_files: BTreeMap::from([(
                        FileId(0),
                        canon.to_string_lossy().into_owned(),
                    )]),
                    source_snapshots: BTreeMap::new(),
                    async_capacity_report: None,
                    wasm_receipt: None,
                });
            }
        };
        let entry = SourceUnit::new(
            FileId(0),
            ModuleId(0),
            canon.to_string_lossy().into_owned(),
            entry_src.text.as_ref().to_owned(),
        );
        let entry_dir = canon
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        self.prepare_verified_with_input(
            &entry,
            Some(&entry_dir),
            options,
            retain_sources,
            &mut |_| {},
            input,
            None,
            None,
        )
    }

    pub fn prepare_verified_source_with_observer(
        &mut self,
        source: &SourceUnit,
        options: &CompileOptions,
        retain_sources: bool,
        observer: &mut dyn FnMut(&QueryEvent),
    ) -> FrontendResult {
        self.prepare_verified(source, None, options, retain_sources, observer)
    }

    pub fn compile_source_with_observer(
        &mut self,
        source: &SourceUnit,
        options: &CompileOptions,
        observer: &mut dyn FnMut(&QueryEvent),
    ) -> CompileReport {
        self.compile_units_with_observer(source, None, options, observer)
    }

    fn parse_cached(
        &mut self,
        source: &SourceUnit,
        options: &CompileOptions,
        report: &mut CompileReport,
        observer: &mut dyn FnMut(&QueryEvent),
    ) -> Result<Arc<zil_syntax::ast::Module>, Vec<Diagnostic>> {
        let cache_key = ParseCacheKey::from_source(source, &options.limits);
        if let Some(cached) = self.parse_cache.get(&cache_key) {
            let ev = QueryEvent {
                phase: Phase::Parse,
                disposition: QueryDisposition::Reused,
            };
            observer(&ev);
            report.query_events.push(ev);
            report.cache_hit = true;
            return match cached {
                #[cfg(feature = "ide")]
                Ok((m, warnings, _)) => {
                    if !warnings.is_empty() {
                        report.warnings.extend(warnings.iter().cloned());
                    }
                    Ok(Arc::clone(m))
                }
                #[cfg(not(feature = "ide"))]
                Ok((m, warnings)) => {
                    if !warnings.is_empty() {
                        report.warnings.extend(warnings.iter().cloned());
                    }
                    Ok(Arc::clone(m))
                }
                Err(diags) => Err(diags.clone()),
            };
        }
        self.parse_cached_miss(cache_key, source, options, report, observer)
    }

    #[cold]
    #[inline(never)]
    fn parse_cached_miss(
        &mut self,
        cache_key: ParseCacheKey,
        source: &SourceUnit,
        options: &CompileOptions,
        report: &mut CompileReport,
        observer: &mut dyn FnMut(&QueryEvent),
    ) -> Result<Arc<zil_syntax::ast::Module>, Vec<Diagnostic>> {
        let raw = parse_with_limits(source, &options.limits);
        let warnings = raw.warnings.clone();
        #[cfg(feature = "ide")]
        let parsed = raw.into_result().map(|m| (Arc::new(m), warnings, None));
        #[cfg(not(feature = "ide"))]
        let parsed = raw.into_result().map(|m| (Arc::new(m), warnings));
        let ev = QueryEvent {
            phase: Phase::Parse,
            disposition: QueryDisposition::Executed,
        };
        observer(&ev);
        report.query_events.push(ev);
        if self.capacity > 0 {
            self.insert_parse_cache(cache_key, parsed.clone());
        }
        match parsed {
            #[cfg(feature = "ide")]
            Ok((m, warnings, _)) => {
                if !warnings.is_empty() {
                    report.warnings.extend(warnings);
                }
                Ok(m)
            }
            #[cfg(not(feature = "ide"))]
            Ok((m, warnings)) => {
                if !warnings.is_empty() {
                    report.warnings.extend(warnings);
                }
                Ok(m)
            }
            Err(diags) => Err(diags),
        }
    }

    /// Opt-in cached parse that also preserves parser-emitted [`SyntaxNameSpans`]
    /// (E7.3/E7.4). Returns `Ok((ast, name_spans, executed_fresh_parse))` or
    /// `Err((diagnostics, executed_fresh_parse))`. Ordinary CLI compilation uses
    /// [`Self::parse_cached`] and never allocates `SyntaxNameSpans`.
    #[cfg(feature = "ide")]
    pub(crate) fn parse_cached_with_spans(
        &mut self,
        source: &SourceUnit,
        options: &CompileOptions,
        report: &mut CompileReport,
        observer: &mut dyn FnMut(&QueryEvent),
    ) -> ParsedWithSpans {
        let cache_key = ParseCacheKey::from_source(source, &options.limits);
        if let Some(cached) = self.parse_cache.get(&cache_key).cloned() {
            match cached {
                Ok((m, warnings, Some(spans))) => {
                    let ev = QueryEvent {
                        phase: Phase::Parse,
                        disposition: QueryDisposition::Reused,
                    };
                    observer(&ev);
                    report.query_events.push(ev);
                    report.cache_hit = true;
                    report.warnings.extend(warnings);
                    return Ok((m, spans, false));
                }
                Err(diags) => {
                    let ev = QueryEvent {
                        phase: Phase::Parse,
                        disposition: QueryDisposition::Reused,
                    };
                    observer(&ev);
                    report.query_events.push(ev);
                    report.cache_hit = true;
                    return Err((diags, false));
                }
                Ok((_, _, None)) => {
                    // Cached entry came from an ordinary compile without name spans;
                    // upgrade it with exact parser token spans once.
                }
            }
        }
        let (raw, spans) = parse_with_limits_and_name_spans(source, &options.limits);
        let warnings = raw.warnings.clone();
        let spans_arc = Arc::new(spans);
        let parsed = raw
            .into_result()
            .map(|m| (Arc::new(m), warnings, Some(Arc::clone(&spans_arc))));
        let ev = QueryEvent {
            phase: Phase::Parse,
            disposition: QueryDisposition::Executed,
        };
        observer(&ev);
        report.query_events.push(ev);
        if self.capacity > 0 {
            self.insert_parse_cache(cache_key, parsed.clone());
        }
        match parsed {
            Ok((m, warnings, Some(spans))) => {
                report.warnings.extend(warnings);
                Ok((m, spans, true))
            }
            Ok((m, warnings, None)) => {
                report.warnings.extend(warnings);
                Ok((m, spans_arc, true))
            }
            Err(diags) => Err((diags, true)),
        }
    }

    fn compile_units_with_observer(
        &mut self,
        source: &SourceUnit,
        search_root: Option<&Path>,
        options: &CompileOptions,
        observer: &mut dyn FnMut(&QueryEvent),
    ) -> CompileReport {
        let telemetry = zil_base::telemetry::InvocationScope::begin();
        let start = Instant::now();
        let mut report = match self.prepare_verified(source, search_root, options, false, observer)
        {
            FrontendResult::Stopped(report) => report,
            FrontendResult::Ready {
                program,
                mut report,
            } => {
                if options.stop_after <= Stage::Lower {
                    report.phase = Phase::Verify;
                    report.seconds = start.elapsed().as_secs_f64();
                    report
                } else {
                    if options.cancellation.is_cancelled() {
                        report.phase = Phase::Codegen;
                        report.status = ResultCategory::Cancelled;
                        report.diagnostics.push(Diagnostic::new(
                            Phase::Codegen,
                            ResultCategory::Cancelled,
                            "E-CANCELLED",
                            "compilation cancelled",
                            None,
                        ));
                    } else {
                        build_verified_module(
                            program.verified_module(),
                            program.deployment().no_heap_async_storage,
                            program.deployment().wasm_entry.clone(),
                            options,
                            &mut report,
                        );
                    }
                    report.seconds = start.elapsed().as_secs_f64();
                    report
                }
            }
        };
        let counts = telemetry.elapsed();
        report.prover_calls = counts.prover_calls;
        report.external_solver_invocations = counts.external_solver_invocations;
        report
    }

    /// Diagnoses a project entry against an immutable [`InputView`] snapshot,
    /// reusing this session's parse cache, incremental typecheck/observed-dependency
    /// baselines, and independent `zil-check` verification.
    ///
    /// Every file read, existence check, directory probe, and module import search
    /// goes exclusively through `input` (unsaved overlays override disk, and
    /// `OverlayEntry::Deleted` masks existing disk files). Both success and failure
    /// reports populate [`DiagnosticReport::sources`] with the exact immutable
    /// [`SourceIdentity`] snapshots actually read during this request.
    pub fn diagnose(
        &mut self,
        entry: &Path,
        input: &dyn InputView,
        options: &CompileOptions,
    ) -> DiagnosticReport {
        self.diagnose_with_observer(entry, input, options, &mut |_| {})
    }

    /// Variant of [`Self::diagnose`] that also forwards [`QueryEvent`] observations.
    pub fn diagnose_with_observer(
        &mut self,
        entry: &Path,
        input: &dyn InputView,
        options: &CompileOptions,
        observer: &mut dyn FnMut(&QueryEvent),
    ) -> DiagnosticReport {
        self.diagnose_inner(
            entry,
            input,
            options,
            observer,
            #[cfg(feature = "ide")]
            None,
            None,
        )
    }

    /// Variant of [`Self::diagnose`] that also forwards [`QueryEvent`] observations
    /// and invokes `on_snapshot` as soon as a same-revision immutable
    /// [`SemanticQuerySnapshot`] is ready (prior to Layer-1 safety solving and
    /// verification), allowing interactive IDE queries to answer without blocking
    /// on `Verify` or cloning the session.
    #[cfg(feature = "ide")]
    pub fn diagnose_with_snapshot_hook(
        &mut self,
        entry: &Path,
        input: &dyn InputView,
        options: &CompileOptions,
        observer: &mut dyn FnMut(&QueryEvent),
        on_snapshot: &mut dyn FnMut(Arc<SemanticQuerySnapshot>),
    ) -> DiagnosticReport {
        self.diagnose_inner(entry, input, options, observer, Some(on_snapshot), None)
    }

    /// Variant of [`Self::diagnose_with_snapshot_hook`] that also reports real-time
    /// execution phases into `phase` for accurate foreground telemetry.
    #[cfg(feature = "ide")]
    pub fn diagnose_with_snapshot_and_phase_hook(
        &mut self,
        entry: &Path,
        input: &dyn InputView,
        options: &CompileOptions,
        observer: &mut dyn FnMut(&QueryEvent),
        on_snapshot: &mut dyn FnMut(Arc<SemanticQuerySnapshot>),
        phase: VerifyPhaseTracker,
    ) -> DiagnosticReport {
        self.diagnose_inner(
            entry,
            input,
            options,
            observer,
            Some(on_snapshot),
            Some(phase),
        )
    }

    #[cfg(feature = "ide")]
    fn diagnose_inner<'f>(
        &mut self,
        entry: &Path,
        input: &dyn InputView,
        options: &CompileOptions,
        observer: &mut dyn FnMut(&QueryEvent),
        mut on_snapshot: Option<&mut (dyn FnMut(Arc<SemanticQuerySnapshot>) + 'f)>,
        phase_tracker: Option<VerifyPhaseTracker>,
    ) -> DiagnosticReport {
        self.diagnose_inner_impl(
            entry,
            input,
            options,
            observer,
            &mut on_snapshot,
            phase_tracker,
        )
    }

    #[cfg(not(feature = "ide"))]
    fn diagnose_inner(
        &mut self,
        entry: &Path,
        input: &dyn InputView,
        options: &CompileOptions,
        observer: &mut dyn FnMut(&QueryEvent),
        phase_tracker: Option<VerifyPhaseTracker>,
    ) -> DiagnosticReport {
        self.diagnose_inner_impl(entry, input, options, observer, phase_tracker)
    }

    #[cfg_attr(not(feature = "ide"), allow(clippy::extra_unused_lifetimes))]
    fn diagnose_inner_impl<'f>(
        &mut self,
        entry: &Path,
        input: &dyn InputView,
        options: &CompileOptions,
        observer: &mut dyn FnMut(&QueryEvent),
        #[cfg(feature = "ide")] on_snapshot: &mut Option<
            &mut (dyn FnMut(Arc<SemanticQuerySnapshot>) + 'f),
        >,
        phase_tracker: Option<VerifyPhaseTracker>,
    ) -> DiagnosticReport {
        const MAX_DRIFT_RETRIES: usize = 2;

        let telemetry = zil_base::telemetry::InvocationScope::begin();
        let start = Instant::now();
        let revision = input.revision();
        let diag_opts = CompileOptions {
            stop_after: options.stop_after.min(Stage::Verify),
            output: None,
            ..options.clone()
        };

        let make_non_committable = |canon_entry: PathBuf,
                                    meta: DiagnosisMeta<'_, '_>,
                                    diag: Diagnostic,
                                    counts: zil_base::telemetry::InvocationCounts|
         -> DiagnosticReport {
            let status = diag.category;
            let phase = diag.phase;
            let report = CompileReport {
                status,
                phase,
                diagnostics: vec![diag],
                warnings: Vec::new(),
                artifacts: BTreeMap::new(),
                input_fingerprint: Fingerprint::ZERO,
                seconds: start.elapsed().as_secs_f64(),
                cache_hit: false,
                commands: Vec::new(),
                native_codegen: None,
                disk_cache: DiskCacheStatus::Disabled,
                query_events: Vec::new(),
                verification_runs: 0,
                verification_attempts: 0,
                candidate_rejections: 0,
                deployment_checks: 0,
                full_fallback_rebuilds: 0,
                prover_calls: counts.prover_calls,
                external_solver_invocations: counts.external_solver_invocations,
                reused_typeck_fns: 0,
                total_typeck_fns: 0,
                reused_cert_fns: 0,
                incremental_reuse: zil_typeck::IncrementalReuseStats::default(),
                fallback_reason: None,
                source_files: BTreeMap::from([(
                    FileId(0),
                    canon_entry.to_string_lossy().into_owned(),
                )]),
                source_snapshots: BTreeMap::new(),
                async_capacity_report: None,
                wasm_receipt: None,
            };
            let outcome = DiagnosticOutcome::from_result_category(status);
            let snapshot_fingerprint = compute_diagnosis_snapshot_fp(
                &canon_entry,
                revision,
                &meta.sources,
                &meta.probed_missing_paths,
            );
            DiagnosticReport {
                entry: canon_entry,
                revision,
                outcome,
                coverage: DiagnosticCoverage::NonCommittable,
                sources: meta.sources,
                probed_missing_paths: meta.probed_missing_paths,
                snapshot_fingerprint,
                report,
            }
        };

        struct PhaseResetGuard(Option<VerifyPhaseTracker>);
        impl Drop for PhaseResetGuard {
            fn drop(&mut self) {
                if let Some(tracker) = &self.0 {
                    tracker.set(ActiveVerifyPhase::Idle);
                }
            }
        }
        let _phase_guard = PhaseResetGuard(phase_tracker.clone());

        for attempt in 0..=MAX_DRIFT_RETRIES {
            let recorded = RecordedInputView::new(input);
            let canon_entry = recorded.canonicalize(entry);
            let mut meta = DiagnosisMeta {
                entry: canon_entry.clone(),
                revision,
                #[cfg(feature = "ide")]
                on_snapshot: on_snapshot.as_deref_mut(),
                phase_tracker: phase_tracker.clone(),
                ..DiagnosisMeta::default()
            };
            meta.set_phase(ActiveVerifyPhase::Frontend);

            if diag_opts.cancellation.is_cancelled() {
                let diag = Diagnostic::new(
                    Phase::Driver,
                    ResultCategory::Cancelled,
                    "E-CANCELLED",
                    "compilation cancelled",
                    None,
                );
                return make_non_committable(canon_entry, meta, diag, telemetry.elapsed());
            }

            let entry_src =
                match recorded.read_file(&canon_entry, diag_opts.limits.max_source_bytes) {
                    Ok(src) => src,
                    Err(err) => {
                        let is_not_found = matches!(err, InputError::NotFound);
                        let is_io = matches!(err, InputError::Io(_));
                        if is_not_found {
                            meta.probed_missing_paths.insert(canon_entry.clone());
                        }
                        if !is_io {
                            match recorded.verify_consistent() {
                                Ok(()) => {}
                                Err(InputConsistencyError::Drift(_))
                                    if attempt < MAX_DRIFT_RETRIES
                                        && !diag_opts.cancellation.is_cancelled() =>
                                {
                                    continue;
                                }
                                Err(consistency_err) => {
                                    return make_non_committable(
                                        canon_entry,
                                        meta,
                                        consistency_err.into_diagnostic(),
                                        telemetry.elapsed(),
                                    );
                                }
                            }
                        }
                        let diag = err.into_diagnostic(&canon_entry);
                        let status = diag.category;
                        let phase = diag.phase;
                        let counts = telemetry.elapsed();
                        let report = CompileReport {
                            status,
                            phase,
                            diagnostics: vec![diag],
                            warnings: Vec::new(),
                            artifacts: BTreeMap::new(),
                            input_fingerprint: Fingerprint::ZERO,
                            seconds: start.elapsed().as_secs_f64(),
                            cache_hit: false,
                            commands: Vec::new(),
                            native_codegen: None,
                            disk_cache: DiskCacheStatus::Disabled,
                            query_events: Vec::new(),
                            verification_runs: 0,
                            verification_attempts: 0,
                            candidate_rejections: 0,
                            deployment_checks: 0,
                            full_fallback_rebuilds: 0,
                            prover_calls: counts.prover_calls,
                            external_solver_invocations: counts.external_solver_invocations,
                            reused_typeck_fns: 0,
                            total_typeck_fns: 0,
                            reused_cert_fns: 0,
                            incremental_reuse: zil_typeck::IncrementalReuseStats::default(),
                            fallback_reason: None,
                            source_files: BTreeMap::from([(
                                FileId(0),
                                canon_entry.to_string_lossy().into_owned(),
                            )]),
                            source_snapshots: BTreeMap::new(),
                            async_capacity_report: None,
                            wasm_receipt: None,
                        };
                        let outcome = DiagnosticOutcome::from_result_category(status);
                        let coverage = classify_diagnostic_coverage(
                            outcome,
                            &report,
                            diag_opts.stop_after,
                            &meta.sources,
                        );
                        let snapshot_fingerprint = compute_diagnosis_snapshot_fp(
                            &canon_entry,
                            revision,
                            &meta.sources,
                            &meta.probed_missing_paths,
                        );
                        return DiagnosticReport {
                            entry: canon_entry,
                            revision,
                            outcome,
                            coverage,
                            sources: meta.sources,
                            probed_missing_paths: meta.probed_missing_paths,
                            snapshot_fingerprint,
                            report,
                        };
                    }
                };

            let display_entry = canon_entry.to_string_lossy().into_owned();
            meta.sources.insert(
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
            let entry_unit = SourceUnit::new(
                FileId(0),
                ModuleId(0),
                display_entry,
                entry_src.text.as_ref().to_owned(),
            );
            let entry_dir = canon_entry
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));

            let check_consistent = || {
                recorded.verify_consistent()?;
                Ok(Arc::new(recorded.observations()))
            };
            let mut report = match self.prepare_verified_with_input(
                &entry_unit,
                Some(&entry_dir),
                &diag_opts,
                false,
                observer,
                &recorded,
                Some(&mut meta),
                Some(&check_consistent),
            ) {
                FrontendResult::Stopped(report) | FrontendResult::Ready { report, .. } => report,
            };

            if report.status == ResultCategory::Cancelled || diag_opts.cancellation.is_cancelled() {
                if report.status != ResultCategory::Cancelled {
                    let diag = Diagnostic::new(
                        report.phase,
                        ResultCategory::Cancelled,
                        "E-CANCELLED",
                        "compilation cancelled",
                        None,
                    );
                    return make_non_committable(canon_entry, meta, diag, telemetry.elapsed());
                }
                let counts = telemetry.elapsed();
                report.prover_calls = counts.prover_calls;
                report.external_solver_invocations = counts.external_solver_invocations;
                report.seconds = start.elapsed().as_secs_f64();
                let snapshot_fingerprint = compute_diagnosis_snapshot_fp(
                    &canon_entry,
                    revision,
                    &meta.sources,
                    &meta.probed_missing_paths,
                );
                return DiagnosticReport {
                    entry: canon_entry,
                    revision,
                    outcome: DiagnosticOutcome::Cancelled,
                    coverage: DiagnosticCoverage::NonCommittable,
                    sources: meta.sources,
                    probed_missing_paths: meta.probed_missing_paths,
                    snapshot_fingerprint,
                    report,
                };
            }

            let drifted_inside = report.diagnostics.iter().any(|d| d.code == "E-INPUT-DRIFT");
            if drifted_inside {
                if attempt < MAX_DRIFT_RETRIES {
                    continue;
                }
                let counts = telemetry.elapsed();
                report.prover_calls = counts.prover_calls;
                report.external_solver_invocations = counts.external_solver_invocations;
                report.seconds = start.elapsed().as_secs_f64();
                let snapshot_fingerprint = compute_diagnosis_snapshot_fp(
                    &canon_entry,
                    revision,
                    &meta.sources,
                    &meta.probed_missing_paths,
                );
                return DiagnosticReport {
                    entry: canon_entry,
                    revision,
                    outcome: DiagnosticOutcome::InternalError,
                    coverage: DiagnosticCoverage::NonCommittable,
                    sources: meta.sources,
                    probed_missing_paths: meta.probed_missing_paths,
                    snapshot_fingerprint,
                    report,
                };
            }

            // Preserve non-drift infrastructure errors (such as transient I/O failures)
            // directly as NonCommittable InternalError without pointless retries.
            if report.status != ResultCategory::InfraError {
                match recorded.verify_consistent_with_cancel(Some(&diag_opts.cancellation)) {
                    Ok(true) => {}
                    Ok(false) => {
                        let diag = Diagnostic::new(
                            report.phase,
                            ResultCategory::Cancelled,
                            "E-CANCELLED",
                            "compilation cancelled",
                            None,
                        );
                        return make_non_committable(canon_entry, meta, diag, telemetry.elapsed());
                    }
                    Err(InputConsistencyError::Drift(_)) if attempt < MAX_DRIFT_RETRIES => {
                        continue;
                    }
                    Err(consistency_err) => {
                        return make_non_committable(
                            canon_entry,
                            meta,
                            consistency_err.into_diagnostic(),
                            telemetry.elapsed(),
                        );
                    }
                }
            }
            if diag_opts.cancellation.is_cancelled() {
                let diag = Diagnostic::new(
                    report.phase,
                    ResultCategory::Cancelled,
                    "E-CANCELLED",
                    "compilation cancelled",
                    None,
                );
                return make_non_committable(canon_entry, meta, diag, telemetry.elapsed());
            }

            let counts = telemetry.elapsed();
            report.prover_calls = counts.prover_calls;
            report.external_solver_invocations = counts.external_solver_invocations;
            report.seconds = start.elapsed().as_secs_f64();

            let outcome = DiagnosticOutcome::from_result_category(report.status);
            let coverage =
                classify_diagnostic_coverage(outcome, &report, diag_opts.stop_after, &meta.sources);
            let snapshot_fingerprint = compute_diagnosis_snapshot_fp(
                &canon_entry,
                revision,
                &meta.sources,
                &meta.probed_missing_paths,
            );
            #[cfg(feature = "ide")]
            {
                if outcome == DiagnosticOutcome::ResourceLimit {
                    self.evict_semantic_query_for_entry(&canon_entry, &diag_opts);
                }
                meta.frontend_stats.verify_runs += report.verification_runs;
                self.last_frontend_stats = meta.frontend_stats;
                self.session_frontend_totals.add_assign(meta.frontend_stats);
                if coverage != DiagnosticCoverage::NonCommittable
                    && let Some(captured_index) = meta.captured_semantic_index.take()
                    && let Some(seeded_snap) = self.seed_semantic_query_from_diagnose(
                        &canon_entry,
                        revision,
                        snapshot_fingerprint,
                        &diag_opts,
                        recorded.observations(),
                        &meta.sources,
                        &meta.probed_missing_paths,
                        outcome,
                        &report.diagnostics,
                        captured_index,
                    )
                    && meta.early_published_fp != Some(snapshot_fingerprint)
                    && let Some(hook) = meta.on_snapshot.as_deref_mut()
                {
                    hook(seeded_snap);
                }
            }
            return DiagnosticReport {
                entry: canon_entry,
                revision,
                outcome,
                coverage,
                sources: meta.sources,
                probed_missing_paths: meta.probed_missing_paths,
                snapshot_fingerprint,
                report,
            };
        }

        unreachable!("diagnose_inner loop always returns on final attempt")
    }

    /// Runs the shared Layer-1 compilation pipeline (`Syntax -> CT -> Typeck ->
    /// SourceFidelity -> Solve -> Check -> Deployment`) and returns a private
    /// [`VerifiedProgram`] capability on full verification, or [`FrontendResult::Stopped`]
    /// on any error, cancellation, unsupported option, deployment rejection, or
    /// early-stop request (`stop_after <= Stage::Analyze`).
    pub fn prepare_verified(
        &mut self,
        source: &SourceUnit,
        search_root: Option<&Path>,
        options: &CompileOptions,
        retain_sources: bool,
        observer: &mut dyn FnMut(&QueryEvent),
    ) -> FrontendResult {
        self.prepare_verified_with_input(
            source,
            search_root,
            options,
            retain_sources,
            observer,
            &FsInputView,
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_verified_with_input(
        &mut self,
        source: &SourceUnit,
        search_root: Option<&Path>,
        options: &CompileOptions,
        retain_sources: bool,
        observer: &mut dyn FnMut(&QueryEvent),
        input: &dyn InputView,
        meta: Option<&mut DiagnosisMeta<'_, '_>>,
        consistency_check: Option<
            &dyn Fn() -> Result<Arc<RecordedObservations>, InputConsistencyError>,
        >,
    ) -> FrontendResult {
        let telemetry = zil_base::telemetry::InvocationScope::begin();
        let mut res = self.prepare_verified_inner(
            source,
            search_root,
            options,
            retain_sources,
            observer,
            input,
            meta,
            consistency_check,
        );
        let counts = telemetry.elapsed();
        match &mut res {
            FrontendResult::Stopped(report) | FrontendResult::Ready { report, .. } => {
                report.prover_calls = counts.prover_calls;
                report.external_solver_invocations = counts.external_solver_invocations;
            }
        }
        res
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_verified_inner(
        &mut self,
        source: &SourceUnit,
        search_root: Option<&Path>,
        options: &CompileOptions,
        retain_sources: bool,
        observer: &mut dyn FnMut(&QueryEvent),
        input: &dyn InputView,
        mut meta: Option<&mut DiagnosisMeta<'_, '_>>,
        consistency_check: Option<
            &dyn Fn() -> Result<Arc<RecordedObservations>, InputConsistencyError>,
        >,
    ) -> FrontendResult {
        let start = Instant::now();
        let mut report = CompileReport::new(source);

        if options.profile == ExecutionProfile::Managed {
            report.status = ResultCategory::Unsupported;
            report.phase = Phase::Driver;
            report.diagnostics.push(Diagnostic::unsupported(
                Phase::Driver,
                "managed execution profile",
                None,
            ));
            report.seconds = start.elapsed().as_secs_f64();
            return FrontendResult::Stopped(report);
        }

        if options.cancellation.is_cancelled() {
            report.status = ResultCategory::Cancelled;
            report.phase = Phase::Driver;
            report.diagnostics.push(Diagnostic::new(
                Phase::Driver,
                ResultCategory::Cancelled,
                "E-CANCELLED",
                "compilation cancelled",
                None,
            ));
            report.seconds = start.elapsed().as_secs_f64();
            return FrontendResult::Stopped(report);
        }

        let resolved_target = match options.target.resolve() {
            Ok(t) => t,
            Err(err) => {
                let category = if err.unsupported {
                    ResultCategory::Unsupported
                } else {
                    ResultCategory::SafeReject
                };
                report.status = category;
                report.phase = Phase::Driver;
                report.diagnostics.push(Diagnostic::new(
                    Phase::Driver,
                    category,
                    "E-TARGET-UNSUPPORTED",
                    err.message,
                    None,
                ));
                report.seconds = start.elapsed().as_secs_f64();
                return FrontendResult::Stopped(report);
            }
        };

        if source.text.len() > options.limits.max_source_bytes {
            report.status = ResultCategory::ResourceLimit;
            report.phase = Phase::Parse;
            report.diagnostics.push(Diagnostic::limit(
                Phase::Parse,
                "source exceeds max_source_bytes limit",
                None,
            ));
            report.seconds = start.elapsed().as_secs_f64();
            return FrontendResult::Stopped(report);
        }

        #[cfg(feature = "ide")]
        let want_name_spans = meta.is_some() && self.capacity > 0;
        #[cfg(feature = "ide")]
        let (entry_ast, entry_name_spans) = if want_name_spans {
            match self.parse_cached_with_spans(source, options, &mut report, observer) {
                Ok((ast, spans, executed)) => {
                    if executed && let Some(m) = meta.as_deref_mut() {
                        m.frontend_stats.parse_name_span_runs += 1;
                    }
                    (ast, Some(spans))
                }
                Err((diags, executed)) => {
                    if executed && let Some(m) = meta.as_deref_mut() {
                        m.frontend_stats.parse_name_span_runs += 1;
                    }
                    report.phase = Phase::Parse;
                    report.status = highest_category(&diags);
                    report.diagnostics = diags;
                    report.attach_diagnostic_snapshots([(source.file_id, source.text.as_str())]);
                    report.seconds = start.elapsed().as_secs_f64();
                    return FrontendResult::Stopped(report);
                }
            }
        } else {
            let events_before = report.query_events.len();
            match self.parse_cached(source, options, &mut report, observer) {
                Ok(ast) => {
                    if let Some(m) = meta.as_deref_mut()
                        && report.query_events[events_before..]
                            .iter()
                            .any(|e| e.disposition == QueryDisposition::Executed)
                    {
                        m.frontend_stats.parse_plain_runs += 1;
                    }
                    (ast, None)
                }
                Err(diags) => {
                    if let Some(m) = meta.as_deref_mut()
                        && report.query_events[events_before..]
                            .iter()
                            .any(|e| e.disposition == QueryDisposition::Executed)
                    {
                        m.frontend_stats.parse_plain_runs += 1;
                    }
                    report.phase = Phase::Parse;
                    report.status = highest_category(&diags);
                    report.diagnostics = diags;
                    report.attach_diagnostic_snapshots([(source.file_id, source.text.as_str())]);
                    report.seconds = start.elapsed().as_secs_f64();
                    return FrontendResult::Stopped(report);
                }
            }
        };
        #[cfg(not(feature = "ide"))]
        let entry_ast = match self.parse_cached(source, options, &mut report, observer) {
            Ok(ast) => ast,
            Err(diags) => {
                report.phase = Phase::Parse;
                report.status = highest_category(&diags);
                report.diagnostics = diags;
                report.attach_diagnostic_snapshots([(source.file_id, source.text.as_str())]);
                report.seconds = start.elapsed().as_secs_f64();
                return FrontendResult::Stopped(report);
            }
        };

        if options.stop_after <= Stage::Parse {
            if !report.warnings.is_empty() {
                report.attach_diagnostic_snapshots([(source.file_id, source.text.as_str())]);
            }
            report.phase = Phase::Parse;
            report.seconds = start.elapsed().as_secs_f64();
            return FrontendResult::Stopped(report);
        }

        if options.cancellation.is_cancelled() {
            return stop_cancelled(report, Phase::Types, start);
        }

        // Recursively discover imported modules when compiling from a filesystem path.
        struct LoadedMod {
            logical_path: String,
            fs_path: Option<PathBuf>,
            file_id: u32,
            fingerprint: Fingerprint,
            text: String,
            ast: Arc<zil_syntax::ast::Module>,
            #[cfg(feature = "ide")]
            name_spans: Option<Arc<SyntaxNameSpans>>,
            imports: Vec<(String, zil_check::ct_original::CtOriginalImportTarget)>,
            resolved_imports: Vec<ResolvedImportEdge>,
        }
        let mut probed_missing_paths: BTreeSet<PathBuf> = BTreeSet::new();
        let root_fs_path = if search_root.is_some() || options.project.is_some() {
            Some(input.canonicalize(Path::new(&source.path)))
        } else {
            fs::canonicalize(&source.path).ok()
        };
        let mut loaded: Vec<LoadedMod> = vec![LoadedMod {
            logical_path: String::new(),
            fs_path: root_fs_path,
            file_id: source.file_id.0,
            fingerprint: source.fingerprint(),
            text: source.text.clone(),
            ast: entry_ast,
            #[cfg(feature = "ide")]
            name_spans: entry_name_spans,
            imports: Vec::new(),
            resolved_imports: Vec::new(),
        }];
        let mut result = (|| -> FrontendResult {
            let mut by_canonical: HashMap<CanonicalModuleKey, ModuleId> = HashMap::new();
            if let Some(ref root_path) = loaded[0].fs_path {
                by_canonical.insert(CanonicalModuleKey::File(root_path.clone()), ModuleId(0));
            }

            enum PendingSource {
                Embedded(SourceUnit),
                File {
                    path: PathBuf,
                    file_id: FileId,
                    module_id: ModuleId,
                },
            }
            struct PendingLoad {
                logical: String,
                source: PendingSource,
            }

            let parse_workers = std::thread::available_parallelism()
                .map(usize::from)
                .unwrap_or(1)
                .clamp(1, 16);

            let mut frontier_start = 0usize;
            while frontier_start < loaded.len() {
                if options.cancellation.is_cancelled() {
                    return stop_cancelled(report, Phase::Parse, start);
                }
                let frontier_end = loaded.len();
                let mut pending: Vec<PendingLoad> = Vec::new();
                for idx in frontier_start..frontier_end {
                    if options.cancellation.is_cancelled() {
                        return stop_cancelled(report, Phase::Parse, start);
                    }
                    let raw_imports: Vec<(Vec<String>, String, Span)> = loaded[idx]
                        .ast
                        .items
                        .iter()
                        .filter_map(|item| {
                            if let zil_syntax::ast::ItemKind::Import(imp) = &item.kind {
                                let alias = imp
                                    .alias
                                    .clone()
                                    .or_else(|| imp.path.last().cloned())
                                    .unwrap_or_default();
                                Some((imp.path.clone(), alias, item.span))
                            } else {
                                None
                            }
                        })
                        .collect();
                    let mut edges = Vec::with_capacity(raw_imports.len());
                    let mut resolved_edges = Vec::with_capacity(raw_imports.len());
                    for (imp_path, alias, imp_span) in raw_imports {
                        if imp_path.len() == 2 && imp_path[0] == "std" && imp_path[1] == "meta" {
                            edges.push((
                                alias,
                                zil_check::ct_original::CtOriginalImportTarget::Meta,
                            ));
                            continue;
                        }
                        if imp_path.len() == 2 && imp_path[0] == "std" && imp_path[1] == "syntax" {
                            edges.push((
                                alias,
                                zil_check::ct_original::CtOriginalImportTarget::Syntax,
                            ));
                            continue;
                        }
                        let written_path = imp_path.join(".");
                        let resolved = match resolve_import_target(
                            &imp_path,
                            imp_span,
                            loaded[idx].fs_path.as_deref(),
                            search_root,
                            options,
                            input,
                            &mut probed_missing_paths,
                        ) {
                            Ok(Some(r)) => r,
                            Ok(None) => continue,
                            Err(diag) => {
                                report.phase = diag.phase;
                                report.status = diag.category;
                                report.diagnostics = vec![diag];
                                report.seconds = start.elapsed().as_secs_f64();
                                return FrontendResult::Stopped(report);
                            }
                        };
                        let key = match &resolved {
                            ResolvedImportSource::Embedded { canonical_path, .. } => {
                                CanonicalModuleKey::Embedded(canonical_path.clone())
                            }
                            ResolvedImportSource::File(path) => {
                                CanonicalModuleKey::File(input.canonicalize(path))
                            }
                        };
                        let mid = if let Some(&existing_mid) = by_canonical.get(&key) {
                            existing_mid
                        } else {
                            let next_id = (loaded.len() + pending.len()) as u32;
                            let mid = ModuleId(next_id);
                            let file_id = FileId(next_id);
                            let (logical, pending_src) = match resolved {
                                ResolvedImportSource::Embedded {
                                    canonical_path,
                                    virtual_path,
                                    text,
                                } => (
                                    canonical_path,
                                    PendingSource::Embedded(SourceUnit::new(
                                        file_id,
                                        mid,
                                        virtual_path,
                                        text.to_string(),
                                    )),
                                ),
                                ResolvedImportSource::File(path) => {
                                    let canon = match &key {
                                        CanonicalModuleKey::File(p) => p.clone(),
                                        CanonicalModuleKey::Embedded(_) => {
                                            input.canonicalize(&path)
                                        }
                                    };
                                    let logical = canonical_file_module_path(
                                        &canon,
                                        loaded[0].fs_path.as_deref(),
                                        search_root,
                                        options.project.as_deref(),
                                        &imp_path,
                                        input,
                                    );
                                    (
                                        logical,
                                        PendingSource::File {
                                            path: canon,
                                            file_id,
                                            module_id: mid,
                                        },
                                    )
                                }
                            };
                            by_canonical.insert(key, mid);
                            pending.push(PendingLoad {
                                logical,
                                source: pending_src,
                            });
                            mid
                        };
                        edges.push((
                            alias.clone(),
                            zil_check::ct_original::CtOriginalImportTarget::Module(mid),
                        ));
                        resolved_edges.push(ResolvedImportEdge {
                            alias,
                            written_path,
                            target: mid.0 as usize,
                        });
                    }
                    loaded[idx].imports = edges;
                    loaded[idx].resolved_imports = resolved_edges;
                }
                frontier_start = frontier_end;

                if pending.is_empty() {
                    break;
                }

                // Phase A: read source units through `input` (parallelized when batch is large).
                struct ReadUnit {
                    unit: SourceUnit,
                    fs_path: Option<PathBuf>,
                    origin: SourceOrigin,
                    version: Option<i32>,
                    text_arc: Arc<str>,
                    fp: Fingerprint,
                }
                let mut read_results: Vec<Result<ReadUnit, Diagnostic>> =
                    Vec::with_capacity(pending.len());
                let read_one = |src: &PendingSource| -> Result<ReadUnit, Diagnostic> {
                    match src {
                        PendingSource::Embedded(u) => {
                            let text_arc: Arc<str> = Arc::from(u.text.as_str());
                            let fp = u.fingerprint();
                            Ok(ReadUnit {
                                unit: u.clone(),
                                fs_path: None,
                                origin: SourceOrigin::EmbeddedStd,
                                version: None,
                                text_arc,
                                fp,
                            })
                        }
                        PendingSource::File {
                            path,
                            file_id,
                            module_id,
                        } => {
                            let canon = input.canonicalize(path);
                            let src_data = input
                                .read_file(&canon, options.limits.max_source_bytes)
                                .map_err(|e| e.into_diagnostic(&canon))?;
                            let display = canon.to_string_lossy().into_owned();
                            let unit = SourceUnit::new(
                                *file_id,
                                *module_id,
                                display,
                                src_data.text.as_ref().to_owned(),
                            );
                            Ok(ReadUnit {
                                unit,
                                fs_path: Some(canon),
                                origin: src_data.origin,
                                version: src_data.version,
                                text_arc: src_data.text,
                                fp: src_data.fingerprint,
                            })
                        }
                    }
                };
                if parse_workers <= 1 || pending.len() < 8 {
                    for item in &pending {
                        read_results.push(read_one(&item.source));
                    }
                } else {
                    use std::sync::Mutex;
                    use std::sync::atomic::{AtomicUsize, Ordering};

                    let n = pending.len();
                    let next = AtomicUsize::new(0);
                    let slots: Vec<Mutex<Option<Result<ReadUnit, Diagnostic>>>> =
                        (0..n).map(|_| Mutex::new(None)).collect();
                    let w = parse_workers.min(n);
                    std::thread::scope(|scope| {
                        for _ in 0..w {
                            scope.spawn(|| {
                                loop {
                                    if options.cancellation.is_cancelled() {
                                        break;
                                    }
                                    let i = next.fetch_add(1, Ordering::Relaxed);
                                    if i >= n {
                                        break;
                                    }
                                    let res = read_one(&pending[i].source);
                                    if let Ok(mut guard) = slots[i].lock() {
                                        *guard = Some(res);
                                    }
                                }
                            });
                        }
                    });
                    if options.cancellation.is_cancelled() {
                        return stop_cancelled(report, Phase::Parse, start);
                    }
                    for slot in slots {
                        if let Some(res) = slot.into_inner().ok().flatten() {
                            read_results.push(res);
                        }
                    }
                }

                if options.cancellation.is_cancelled() {
                    return stop_cancelled(report, Phase::Parse, start);
                }

                let mut units: Vec<(String, ReadUnit)> = Vec::with_capacity(pending.len());
                for (item, res) in pending.into_iter().zip(read_results) {
                    match res {
                        Ok(ru) => {
                            report
                                .source_files
                                .insert(ru.unit.file_id, ru.unit.path.clone());
                            if let Some(m) = meta.as_deref_mut() {
                                m.sources.insert(
                                    ru.unit.file_id,
                                    SourceIdentity {
                                        file_id: ru.unit.file_id,
                                        module_id: ru.unit.module_id,
                                        logical_path: item.logical.clone(),
                                        path: ru
                                            .fs_path
                                            .clone()
                                            .unwrap_or_else(|| PathBuf::from(&ru.unit.path)),
                                        display_path: ru.unit.path.clone(),
                                        origin: ru.origin,
                                        version: ru.version,
                                        fingerprint: ru.fp,
                                        text: Arc::clone(&ru.text_arc),
                                    },
                                );
                            }
                            units.push((item.logical, ru));
                        }
                        Err(diag) => {
                            if let Some(m) = meta.as_deref_mut() {
                                m.probed_missing_paths
                                    .extend(probed_missing_paths.iter().cloned());
                            }
                            report.phase = diag.phase;
                            report.status = diag.category;
                            report.diagnostics = vec![diag];
                            report.seconds = start.elapsed().as_secs_f64();
                            return FrontendResult::Stopped(report);
                        }
                    }
                }

                // Phase B: parse all uncached source units (parallelized when batch is large).
                if parse_workers <= 1 || units.len() < 8 {
                    for (logical, ru) in units {
                        if options.cancellation.is_cancelled() {
                            return stop_cancelled(report, Phase::Parse, start);
                        }
                        let mod_unit = ru.unit;
                        #[cfg(feature = "ide")]
                        let (mod_ast, mod_spans) = if want_name_spans {
                            match self.parse_cached_with_spans(
                                &mod_unit,
                                options,
                                &mut report,
                                observer,
                            ) {
                                Ok((ast, spans, executed)) => {
                                    if executed && let Some(m) = meta.as_deref_mut() {
                                        m.frontend_stats.parse_name_span_runs += 1;
                                    }
                                    (ast, Some(spans))
                                }
                                Err((diags, executed)) => {
                                    if let Some(m) = meta.as_deref_mut() {
                                        if executed {
                                            m.frontend_stats.parse_name_span_runs += 1;
                                        }
                                        m.probed_missing_paths
                                            .extend(probed_missing_paths.iter().cloned());
                                    }
                                    report.phase = Phase::Parse;
                                    report.status = highest_category(&diags);
                                    report.diagnostics = diags;
                                    report.attach_diagnostic_snapshots([(
                                        mod_unit.file_id,
                                        mod_unit.text.as_str(),
                                    )]);
                                    report.seconds = start.elapsed().as_secs_f64();
                                    return FrontendResult::Stopped(report);
                                }
                            }
                        } else {
                            match self.parse_cached(&mod_unit, options, &mut report, observer) {
                                Ok(ast) => (ast, None),
                                Err(diags) => {
                                    if let Some(m) = meta.as_deref_mut() {
                                        m.probed_missing_paths
                                            .extend(probed_missing_paths.iter().cloned());
                                    }
                                    report.phase = Phase::Parse;
                                    report.status = highest_category(&diags);
                                    report.diagnostics = diags;
                                    report.attach_diagnostic_snapshots([(
                                        mod_unit.file_id,
                                        mod_unit.text.as_str(),
                                    )]);
                                    report.seconds = start.elapsed().as_secs_f64();
                                    return FrontendResult::Stopped(report);
                                }
                            }
                        };
                        #[cfg(not(feature = "ide"))]
                        let mod_ast =
                            match self.parse_cached(&mod_unit, options, &mut report, observer) {
                                Ok(ast) => ast,
                                Err(diags) => {
                                    if let Some(m) = meta.as_deref_mut() {
                                        m.probed_missing_paths
                                            .extend(probed_missing_paths.iter().cloned());
                                    }
                                    report.phase = Phase::Parse;
                                    report.status = highest_category(&diags);
                                    report.diagnostics = diags;
                                    report.attach_diagnostic_snapshots([(
                                        mod_unit.file_id,
                                        mod_unit.text.as_str(),
                                    )]);
                                    report.seconds = start.elapsed().as_secs_f64();
                                    return FrontendResult::Stopped(report);
                                }
                            };
                        loaded.push(LoadedMod {
                            logical_path: logical,
                            fs_path: ru.fs_path,
                            file_id: mod_unit.file_id.0,
                            fingerprint: ru.fp,
                            text: mod_unit.text,
                            ast: mod_ast,
                            #[cfg(feature = "ide")]
                            name_spans: mod_spans,
                            imports: Vec::new(),
                            resolved_imports: Vec::new(),
                        });
                    }
                } else {
                    use std::sync::Mutex;
                    use std::sync::atomic::{AtomicUsize, Ordering};

                    let n = units.len();
                    let mut keys: Vec<ParseCacheKey> = Vec::with_capacity(n);
                    let mut cached_hits: Vec<Option<ParseCacheEntry>> = Vec::with_capacity(n);
                    let mut miss_indices: Vec<usize> = Vec::new();
                    for (i, (_, ru)) in units.iter().enumerate() {
                        let key = ParseCacheKey::from_source(&ru.unit, &options.limits);
                        keys.push(key);
                        if let Some(hit) = self.parse_cache.get(&key) {
                            #[cfg(feature = "ide")]
                            let usable =
                                !want_name_spans || matches!(hit, Err(_) | Ok((_, _, Some(_))));
                            #[cfg(not(feature = "ide"))]
                            let usable = true;
                            if usable {
                                cached_hits.push(Some(hit.clone()));
                            } else {
                                cached_hits.push(None);
                                miss_indices.push(i);
                            }
                        } else {
                            cached_hits.push(None);
                            miss_indices.push(i);
                        }
                    }

                    let mut parsed_misses: Vec<Option<ParseCacheEntry>> =
                        vec![None; miss_indices.len()];
                    if !miss_indices.is_empty() {
                        let m = miss_indices.len();
                        let next = AtomicUsize::new(0);
                        let slots: Vec<Mutex<Option<ParseCacheEntry>>> =
                            (0..m).map(|_| Mutex::new(None)).collect();
                        let w = parse_workers.min(m);
                        std::thread::scope(|scope| {
                            for _ in 0..w {
                                scope.spawn(|| {
                                    loop {
                                        if options.cancellation.is_cancelled() {
                                            break;
                                        }
                                        let pos = next.fetch_add(1, Ordering::Relaxed);
                                        if pos >= m {
                                            break;
                                        }
                                        let u = &units[miss_indices[pos]].1.unit;
                                        #[cfg(feature = "ide")]
                                        let parsed = if want_name_spans {
                                            let (raw, spans) = parse_with_limits_and_name_spans(
                                                u,
                                                &options.limits,
                                            );
                                            let warnings = raw.warnings.clone();
                                            let spans_arc = Arc::new(spans);
                                            raw.into_result()
                                                .map(|m| (Arc::new(m), warnings, Some(spans_arc)))
                                        } else {
                                            let raw = parse_with_limits(u, &options.limits);
                                            let warnings = raw.warnings.clone();
                                            raw.into_result().map(|m| (Arc::new(m), warnings, None))
                                        };
                                        #[cfg(not(feature = "ide"))]
                                        let parsed = {
                                            let raw = parse_with_limits(u, &options.limits);
                                            let warnings = raw.warnings.clone();
                                            raw.into_result().map(|m| (Arc::new(m), warnings))
                                        };
                                        if let Ok(mut guard) = slots[pos].lock() {
                                            *guard = Some(parsed);
                                        }
                                    }
                                });
                            }
                        });
                        if options.cancellation.is_cancelled() {
                            return stop_cancelled(report, Phase::Parse, start);
                        }
                        for (pos, slot) in slots.into_iter().enumerate() {
                            parsed_misses[pos] = slot.into_inner().ok().flatten();
                        }
                    }

                    let mut miss_cursor = 0usize;
                    for (i, (logical, ru)) in units.into_iter().enumerate() {
                        let mod_unit = ru.unit;
                        let parsed = if let Some(hit) = cached_hits[i].take() {
                            let ev = QueryEvent {
                                phase: Phase::Parse,
                                disposition: QueryDisposition::Reused,
                            };
                            observer(&ev);
                            report.query_events.push(ev);
                            report.cache_hit = true;
                            hit
                        } else {
                            let res = parsed_misses[miss_cursor].take().unwrap_or_else(|| {
                                #[cfg(feature = "ide")]
                                {
                                    if want_name_spans {
                                        let (raw, spans) = parse_with_limits_and_name_spans(
                                            &mod_unit,
                                            &options.limits,
                                        );
                                        let warnings = raw.warnings.clone();
                                        let spans_arc = Arc::new(spans);
                                        raw.into_result()
                                            .map(|m| (Arc::new(m), warnings, Some(spans_arc)))
                                    } else {
                                        let raw = parse_with_limits(&mod_unit, &options.limits);
                                        let warnings = raw.warnings.clone();
                                        raw.into_result().map(|m| (Arc::new(m), warnings, None))
                                    }
                                }
                                #[cfg(not(feature = "ide"))]
                                {
                                    let raw = parse_with_limits(&mod_unit, &options.limits);
                                    let warnings = raw.warnings.clone();
                                    raw.into_result().map(|m| (Arc::new(m), warnings))
                                }
                            });
                            miss_cursor += 1;
                            let ev = QueryEvent {
                                phase: Phase::Parse,
                                disposition: QueryDisposition::Executed,
                            };
                            observer(&ev);
                            report.query_events.push(ev);
                            if self.capacity > 0 {
                                self.insert_parse_cache(keys[i], res.clone());
                            }
                            res
                        };
                        #[cfg(feature = "ide")]
                        let (mod_ast, mod_spans) = match parsed {
                            Ok((ast, warnings, spans)) => {
                                report.warnings.extend(warnings);
                                (ast, spans)
                            }
                            Err(diags) => {
                                if let Some(m) = meta.as_deref_mut() {
                                    m.probed_missing_paths
                                        .extend(probed_missing_paths.iter().cloned());
                                }
                                report.phase = Phase::Parse;
                                report.status = highest_category(&diags);
                                report.diagnostics = diags;
                                report.attach_diagnostic_snapshots([(
                                    mod_unit.file_id,
                                    mod_unit.text.as_str(),
                                )]);
                                report.seconds = start.elapsed().as_secs_f64();
                                return FrontendResult::Stopped(report);
                            }
                        };
                        #[cfg(not(feature = "ide"))]
                        let mod_ast = match parsed {
                            Ok((ast, warnings)) => {
                                report.warnings.extend(warnings);
                                ast
                            }
                            Err(diags) => {
                                if let Some(m) = meta.as_deref_mut() {
                                    m.probed_missing_paths
                                        .extend(probed_missing_paths.iter().cloned());
                                }
                                report.phase = Phase::Parse;
                                report.status = highest_category(&diags);
                                report.diagnostics = diags;
                                report.attach_diagnostic_snapshots([(
                                    mod_unit.file_id,
                                    mod_unit.text.as_str(),
                                )]);
                                report.seconds = start.elapsed().as_secs_f64();
                                return FrontendResult::Stopped(report);
                            }
                        };
                        loaded.push(LoadedMod {
                            logical_path: logical,
                            fs_path: ru.fs_path,
                            file_id: mod_unit.file_id.0,
                            fingerprint: ru.fp,
                            text: mod_unit.text,
                            ast: mod_ast,
                            #[cfg(feature = "ide")]
                            name_spans: mod_spans,
                            imports: Vec::new(),
                            resolved_imports: Vec::new(),
                        });
                    }
                }
            }
            if let Some(m) = meta.as_deref_mut() {
                m.probed_missing_paths
                    .extend(probed_missing_paths.iter().cloned());
            }

            if let Some(check_consistent) = consistency_check
                && let Err(err) = check_consistent()
            {
                return stop_input_consistency(report, Phase::Parse, start, err);
            }

            // Reject user declarations of reserved built-in type family `Option`.
            for m in &loaded {
                for item in &m.ast.items {
                    let reserved_name = match &item.kind {
                        zil_syntax::ast::ItemKind::Enum(e) => Some(e.name.as_str()),
                        zil_syntax::ast::ItemKind::Aggregate(a) => Some(a.name.as_str()),
                        zil_syntax::ast::ItemKind::TypeAlias(t) => Some(t.name.as_str()),
                        _ => None,
                    };
                    if reserved_name == Some("Option") {
                        report.phase = Phase::Expand;
                        report.status = ResultCategory::SafeReject;
                        report.diagnostics.push(Diagnostic::error(
                            Phase::Expand,
                            "E-GENERIC-ARGUMENT",
                            Some(item.span),
                            "Option is a reserved built-in type family",
                        ));
                        report.seconds = start.elapsed().as_secs_f64();
                        return FrontendResult::Stopped(report);
                    }
                }
            }

            let ast_pairs: Vec<(&str, &zil_syntax::ast::Module)> = loaded
                .iter()
                .map(|m| (m.logical_path.as_str(), m.ast.as_ref()))
                .collect();
            let fidelity_import_vecs: Vec<Vec<(&str, &str)>> = loaded
                .iter()
                .map(|m| {
                    m.resolved_imports
                        .iter()
                        .map(|e| (e.alias.as_str(), loaded[e.target].logical_path.as_str()))
                        .collect()
                })
                .collect();
            let fidelity_imports: Vec<&[(&str, &str)]> =
                fidelity_import_vecs.iter().map(Vec::as_slice).collect();
            let ct_import_vecs: Vec<Vec<zil_check::ct_original::CtOriginalImport<'_>>> = loaded
                .iter()
                .map(|m| {
                    m.imports
                        .iter()
                        .map(|(alias, target)| zil_check::ct_original::CtOriginalImport {
                            alias: alias.as_str(),
                            target: *target,
                        })
                        .collect()
                })
                .collect();
            let ct_mods: Vec<zil_check::ct_original::CtOriginalModule<'_>> = loaded
                .iter()
                .zip(ct_import_vecs.iter())
                .map(|(m, imps)| zil_check::ct_original::CtOriginalModule {
                    syntax: m.ast.as_ref(),
                    imports: imps.as_slice(),
                })
                .collect();
            if options.cancellation.is_cancelled() {
                return stop_cancelled(report, Phase::Ct, start);
            }
            let mut ct_meter = zil_check::ct_original::CtVerificationMeter::new(
                options.limits.max_analysis_steps as u64,
            );
            if let Err(ct_diags) = zil_check::ct_original::verify_ct_original_definitions(
                &ct_mods,
                &[],
                &options.target,
                &options.limits,
                &mut ct_meter,
            ) {
                report.phase = Phase::Ct;
                report.status = highest_category(&ct_diags);
                report.diagnostics = ct_diags;
                report.seconds = start.elapsed().as_secs_f64();
                return FrontendResult::Stopped(report);
            }
            if options.cancellation.is_cancelled() {
                return stop_cancelled(report, Phase::Ct, start);
            }

            let mod_fps: Vec<(&str, Fingerprint)> = loaded
                .iter()
                .map(|m| (m.logical_path.as_str(), m.fingerprint))
                .collect();
            let base_sem_key =
                semantic_cache::program_semantic_key(&mod_fps, &options.target, &options.limits);
            let program_sem_key = {
                let mut h = zil_base::FingerprintBuilder::new();
                h.update(b"zil.driver.sem_key.graph.v1\0");
                h.update(&base_sem_key.0);
                h.update(&(loaded.len() as u64).to_le_bytes());
                for m in &loaded {
                    h.update(m.logical_path.as_bytes());
                    h.update(b"\0");
                    h.update(&(m.resolved_imports.len() as u64).to_le_bytes());
                    for e in &m.resolved_imports {
                        h.update(e.alias.as_bytes());
                        h.update(b"\0");
                        h.update(e.written_path.as_bytes());
                        h.update(b"\0");
                        h.update(loaded[e.target].logical_path.as_bytes());
                        h.update(b"\0");
                    }
                }
                h.update(&(probed_missing_paths.len() as u64).to_le_bytes());
                for p in &probed_missing_paths {
                    h.update(p.to_string_lossy().as_bytes());
                    h.update(b"\0");
                }
                h.digest()
            };
            let inc_scope_key =
                semantic_cache::baseline_scope_key(&source.path, &options.target, &options.limits);

            // Fast-Path A: consult trusted-local whole-program semantic candidate cache
            // (in-memory session first, then explicit `--semantic-cache DIR`). Any cached
            // candidate MUST pass fresh `verify_ct_original_definitions` (above), fresh
            // `check_fidelity`, AND fresh `check_module` (`verification_runs == 1`).
            let root_mod_path = loaded
                .first()
                .map(|m| m.logical_path.as_str())
                .unwrap_or("");
            let mut verified_from_semantic_cache: Option<(
                zil_check::VerifiedModule,
                VerifiedEntryTable,
                Option<Arc<zil_ir::body::SourceMap>>,
            )> = None;
            let mut semantic_cache_poisoned = false;
            if options.stop_after >= Stage::Verify {
                struct FastPathACandidate {
                    module: Arc<zil_ir::body::Module>,
                    source_map: Arc<zil_ir::body::SourceMap>,
                    cert: Arc<zil_ir::body::Certificate>,
                    observed_baseline: Option<Arc<zil_typeck::ObservedBaseline>>,
                    #[cfg(feature = "ide")]
                    semantic_index: Option<Arc<zil_typeck::semantic_index::SemanticIndex>>,
                    #[cfg(feature = "ide")]
                    scope_matches: bool,
                }
                let mem_candidate = self
                    .semantic_snapshots
                    .iter()
                    .find(|s| s.key == program_sem_key)
                    .map(|s| FastPathACandidate {
                        module: Arc::clone(&s.module),
                        source_map: Arc::clone(&s.source_map),
                        cert: Arc::clone(&s.cert),
                        observed_baseline: s.observed_baseline.clone(),
                        #[cfg(feature = "ide")]
                        semantic_index: s.semantic_index.clone(),
                        #[cfg(feature = "ide")]
                        scope_matches: s.scope_key == inc_scope_key,
                    });
                let from_disk = mem_candidate.is_none();
                let candidate = mem_candidate.or_else(|| {
                    options.semantic_cache.as_deref().and_then(|dir| {
                        semantic_cache::read_disk_semantic_candidate(dir, program_sem_key).map(
                            |(m, sm, c)| FastPathACandidate {
                                module: Arc::new(m),
                                source_map: Arc::new(sm),
                                cert: Arc::new(c),
                                observed_baseline: None,
                                #[cfg(feature = "ide")]
                                semantic_index: None,
                                #[cfg(feature = "ide")]
                                scope_matches: false,
                            },
                        )
                    })
                });
                let analysis_steps = options.limits.max_analysis_steps as u64;
                if let Some(cand) = candidate {
                    let cand_mod = cand.module;
                    let cand_smap = cand.source_map;
                    let cand_cert = cand.cert;
                    let cand_obs = cand.observed_baseline;
                    #[cfg(feature = "ide")]
                    let cand_sem_idx = cand.semantic_index;
                    #[cfg(feature = "ide")]
                    let cand_scope_matches = cand.scope_matches;
                    if options.cancellation.is_cancelled() {
                        return stop_cancelled(report, Phase::Verify, start);
                    }
                    if let Ok(cand_fidelity) = verify_fidelity_shared_with_imports(
                        Arc::clone(&cand_mod),
                        Arc::clone(&cand_smap),
                        &ast_pairs,
                        &fidelity_imports,
                    ) {
                        #[cfg(feature = "ide")]
                        if let Some(m) = meta.as_deref_mut()
                            && let Err(abort) = maybe_publish_fast_path_a_early_cold(
                                m,
                                cand_scope_matches,
                                &cand_sem_idx,
                                &options.cancellation,
                                consistency_check,
                            )
                        {
                            return stop_early_publish_abort(report, Phase::Verify, start, abort);
                        }
                        #[cfg(not(feature = "ide"))]
                        if let Some(m) = meta.as_deref_mut() {
                            m.set_phase(ActiveVerifyPhase::Layer1Verify);
                        }
                        if options.cancellation.is_cancelled() {
                            return stop_cancelled(report, Phase::Verify, start);
                        }
                        report.verification_attempts += 1;
                        match check_module_shared_for_target_with_cancel(
                            cand_mod,
                            &cand_cert,
                            resolved_target,
                            CheckBudget {
                                steps: analysis_steps,
                            },
                            Some(&options.cancellation),
                        ) {
                            Ok(v) => {
                                if options.cancellation.is_cancelled() {
                                    return stop_cancelled(report, Phase::Verify, start);
                                }
                                if let Some(check_consistent) = consistency_check
                                    && let Err(err) = check_consistent()
                                {
                                    return stop_input_consistency(
                                        report,
                                        Phase::Verify,
                                        start,
                                        err,
                                    );
                                }
                                if let Ok(cand_entries) =
                                    verify_entries_with_fidelity(&v, &cand_fidelity, root_mod_path)
                                {
                                    report.verification_runs += 1;
                                    let fn_cnt = v.module().functions.len();
                                    report.reused_typeck_fns = fn_cnt;
                                    report.total_typeck_fns = fn_cnt;
                                    report.reused_cert_fns = fn_cnt;
                                    #[cfg(feature = "ide")]
                                    if let (Some(m), Some(idx)) =
                                        (meta.as_deref_mut(), cand_sem_idx)
                                    {
                                        m.captured_semantic_index = Some(idx);
                                    }
                                    let retained_smap = if from_disk && self.capacity > 0 {
                                        let smap_for_prog =
                                            retain_sources.then(|| Arc::clone(&cand_smap));
                                        self.store_semantic_snapshot(
                                            program_sem_key,
                                            inc_scope_key,
                                            Arc::from([]),
                                            v.shared_module(),
                                            cand_smap,
                                            cand_cert,
                                            None,
                                            #[cfg(feature = "ide")]
                                            None,
                                        );
                                        self.mark_observed_graph_unavailable();
                                        smap_for_prog
                                    } else {
                                        if !from_disk {
                                            // Promote exact hit snapshot to MRU so subsequent edits diff
                                            // against this restored state (A -> B -> A -> C).
                                            if let Some(pos) = self
                                                .semantic_snapshots
                                                .iter()
                                                .position(|s| s.key == program_sem_key)
                                                && let Some(hit) =
                                                    self.semantic_snapshots.remove(pos)
                                            {
                                                self.semantic_snapshots.push_back(hit);
                                            }
                                            if let Some(hit_obs) = cand_obs {
                                                if !self
                                                    .observed_graph
                                                    .is_valid_for(program_sem_key)
                                                {
                                                    self.sync_observed_graph_now(
                                                        inc_scope_key,
                                                        program_sem_key,
                                                        hit_obs,
                                                    );
                                                }
                                            } else {
                                                self.mark_observed_graph_unavailable();
                                            }
                                        } else {
                                            self.mark_observed_graph_unavailable();
                                        }
                                        retain_sources.then_some(cand_smap)
                                    };
                                    let types_ev = QueryEvent {
                                        phase: Phase::Types,
                                        disposition: QueryDisposition::Reused,
                                    };
                                    observer(&types_ev);
                                    report.query_events.push(types_ev);
                                    let analyze_ev = QueryEvent {
                                        phase: Phase::Analyze,
                                        disposition: QueryDisposition::Reused,
                                    };
                                    observer(&analyze_ev);
                                    report.query_events.push(analyze_ev);
                                    report.cache_hit = true;
                                    verified_from_semantic_cache =
                                        Some((v, cand_entries, retained_smap));
                                } else {
                                    report.candidate_rejections += 1;
                                    report.full_fallback_rebuilds += 1;
                                    report.fallback_reason =
                                        Some("cached_candidate_entries_rejected".to_string());
                                    semantic_cache_poisoned = true;
                                    self.purge_incremental_state(
                                        Some(program_sem_key),
                                        inc_scope_key,
                                        options.semantic_cache.as_deref(),
                                    );
                                }
                            }
                            Err(e) => {
                                let (cat, diag) = classify_check_error(&e);
                                if matches!(
                                    cat,
                                    ResultCategory::Cancelled
                                        | ResultCategory::ResourceLimit
                                        | ResultCategory::InfraError
                                ) {
                                    report.phase = Phase::Verify;
                                    report.status = cat;
                                    report.diagnostics.push(diag);
                                    report.seconds = start.elapsed().as_secs_f64();
                                    return FrontendResult::Stopped(report);
                                }
                                report.candidate_rejections += 1;
                                report.full_fallback_rebuilds += 1;
                                report.fallback_reason =
                                    Some("cached_candidate_check_rejected".to_string());
                                semantic_cache_poisoned = true;
                                self.purge_incremental_state(
                                    Some(program_sem_key),
                                    inc_scope_key,
                                    options.semantic_cache.as_deref(),
                                );
                            }
                        }
                    } else {
                        report.candidate_rejections += 1;
                        report.full_fallback_rebuilds += 1;
                        report.fallback_reason =
                            Some("cached_candidate_fidelity_rejected".to_string());
                        semantic_cache_poisoned = true;
                        self.purge_incremental_state(
                            Some(program_sem_key),
                            inc_scope_key,
                            options.semantic_cache.as_deref(),
                        );
                    }
                }
            }

            let (verified, entries, retained_smap) = if let Some(triple) =
                verified_from_semantic_cache
            {
                triple
            } else {
                let mut ct = body_pipeline::InterpCtEvaluator::from_limits(&options.limits);
                let mod_inputs: Vec<ModuleInput<'_>> = loaded
                    .iter()
                    .map(|m| ModuleInput {
                        path: m.logical_path.clone(),
                        ast: m.ast.as_ref(),
                        resolved_imports: Some(m.resolved_imports.as_slice()),
                    })
                    .collect();

                // Compute export-signature dependency records when incremental reuse
                // (in-RAM resident session or explicit `--semantic-cache DIR`) is active.
                let inc_enabled = self.capacity > 0 || options.semantic_cache.is_some();
                let obs_enabled = self.capacity > 0;
                let (
                    file_ids,
                    text_fps,
                    curr_dep_records,
                    curr_coherence_fps,
                    curr_suspend_summaries,
                ) = if inc_enabled {
                    let file_ids: Vec<u32> = loaded.iter().map(|m| m.file_id).collect();
                    let text_fps: Vec<Fingerprint> = loaded.iter().map(|m| m.fingerprint).collect();
                    let source_texts: Vec<&str> = loaded.iter().map(|m| m.text.as_str()).collect();
                    let import_edges: Vec<Vec<usize>> =
                        loaded
                            .iter()
                            .map(|m| {
                                m.imports
                            .iter()
                            .filter_map(|(_, tgt)| match tgt {
                                zil_check::ct_original::CtOriginalImportTarget::Module(mid) => {
                                    Some(mid.0 as usize)
                                }
                                zil_check::ct_original::CtOriginalImportTarget::Meta
                                | zil_check::ct_original::CtOriginalImportTarget::Syntax => None,
                            })
                            .collect()
                            })
                            .collect();
                    let ast_arcs: Vec<Arc<zil_syntax::ast::Module>> = if obs_enabled {
                        loaded.iter().map(|m| Arc::clone(&m.ast)).collect()
                    } else {
                        Vec::new()
                    };
                    let (recs, cohs, susps) = zil_typeck::compute_module_dep_records_cached(
                        &mod_inputs,
                        &ast_arcs,
                        &file_ids,
                        &text_fps,
                        &source_texts,
                        &import_edges,
                        obs_enabled.then_some(&mut self.module_export_fp_cache),
                    );
                    (file_ids, text_fps, recs, cohs, Some(susps))
                } else {
                    (Vec::new(), Vec::new(), Vec::new(), Vec::new(), None)
                };

                // Fast-Path B: look for an incremental baseline (in-RAM session first,
                // then disk `base-<scope>.zbase` when `--semantic-cache DIR` is active),
                // unless Fast-Path A just detected a tampered/forged candidate.
                struct BaselineCandidate {
                    dep_records: Arc<[zil_typeck::ModuleDepRecord]>,
                    module: Arc<zil_ir::body::Module>,
                    source_map: Arc<zil_ir::body::SourceMap>,
                    cert: Arc<zil_ir::body::Certificate>,
                    observed_baseline: Option<Arc<zil_typeck::ObservedBaseline>>,
                    #[cfg(feature = "ide")]
                    semantic_index: Option<Arc<zil_typeck::semantic_index::SemanticIndex>>,
                }
                let mem_baseline = if semantic_cache_poisoned {
                    None
                } else {
                    self.semantic_snapshots
                        .iter()
                        .rev()
                        .find(|s| s.scope_key == inc_scope_key && !s.dep_records.is_empty())
                        .map(|s| BaselineCandidate {
                            dep_records: Arc::clone(&s.dep_records),
                            module: Arc::clone(&s.module),
                            source_map: Arc::clone(&s.source_map),
                            cert: Arc::clone(&s.cert),
                            observed_baseline: s.observed_baseline.clone(),
                            #[cfg(feature = "ide")]
                            semantic_index: s.semantic_index.clone(),
                        })
                };
                let baseline = if semantic_cache_poisoned {
                    None
                } else {
                    mem_baseline.or_else(|| {
                        options.semantic_cache.as_deref().and_then(|dir| {
                            semantic_cache::read_disk_incremental_baseline(dir, inc_scope_key).map(
                                |(recs, m, sm, c)| BaselineCandidate {
                                    dep_records: Arc::from(recs),
                                    module: Arc::new(m),
                                    source_map: Arc::new(sm),
                                    cert: Arc::new(c),
                                    observed_baseline: None,
                                    #[cfg(feature = "ide")]
                                    semantic_index: None,
                                },
                            )
                        })
                    })
                };

                if options.cancellation.is_cancelled() {
                    return stop_cancelled(report, Phase::Types, start);
                }
                let typeck_limits = TypeckLimits {
                    instances: options.limits.max_functions,
                    target: resolved_target,
                    ..TypeckLimits::default()
                };
                let analysis_steps = options.limits.max_analysis_steps as u64;
                #[cfg(feature = "ide")]
                let sem_inputs: Vec<
                    zil_typeck::semantic_index::SemanticModuleInput<'_>,
                > = if want_name_spans && loaded.iter().all(|m| m.name_spans.is_some()) {
                    loaded
                        .iter()
                        .map(|m| zil_typeck::semantic_index::SemanticModuleInput {
                            path: m.logical_path.clone(),
                            file_id: FileId(m.file_id),
                            text: m.text.as_str(),
                            ast: m.ast.as_ref(),
                            name_spans: m
                                .name_spans
                                .as_deref()
                                .expect("checked all name_spans Some"),
                            resolved_imports: Some(m.resolved_imports.as_slice()),
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                let mut used_incremental = false;
                #[cfg(feature = "ide")]
                let mut captured_idx: Option<
                    Arc<zil_typeck::semantic_index::SemanticIndex>,
                > = None;
                let lowered = if let Some(ref base_cand) = baseline {
                    let base_recs = &base_cand.dep_records;
                    let base_mod = &base_cand.module;
                    let base_smap = &base_cand.source_map;
                    let base_cert = &base_cand.cert;
                    let base_obs = &base_cand.observed_baseline;
                    #[cfg(feature = "ide")]
                    let base_sem_index = &base_cand.semantic_index;
                    let reusable =
                        zil_typeck::compute_reusable_modules(&curr_dep_records, base_recs);
                    if !reusable.is_empty() || base_obs.is_some() {
                        let obs_ctx = obs_enabled.then(|| zil_typeck::ObservedContext {
                            file_ids: &file_ids,
                            text_fps: &text_fps,
                            coherence_fps: &curr_coherence_fps,
                            prev: base_obs.as_deref(),
                            suspend_summaries: curr_suspend_summaries.as_ref(),
                        });
                        // E7.9: bind `prev_index` strictly to the exact verified compilation
                        // baseline selected above (never an unrelated fast/partial query index).
                        #[cfg(feature = "ide")]
                        let mut exact_incremental_error = false;
                        let inc_res = lower_program_for_session(
                            &mod_inputs,
                            typeck_limits,
                            Some(&mut ct),
                            Some(zil_typeck::IncrementalBaseline {
                                prev_module: base_mod,
                                prev_source_map: base_smap,
                                prev_cert: Some(base_cert.as_ref()),
                                reusable_modules: &reusable,
                            }),
                            obs_ctx,
                            &options.cancellation,
                            #[cfg(feature = "ide")]
                            &sem_inputs,
                            #[cfg(feature = "ide")]
                            base_sem_index.as_deref(),
                            #[cfg(feature = "ide")]
                            &mut captured_idx,
                            #[cfg(feature = "ide")]
                            Some(&mut exact_incremental_error),
                            #[cfg(feature = "ide")]
                            &mut meta,
                            #[cfg(feature = "ide")]
                            consistency_check,
                        );
                        match inc_res {
                            Ok(l) => {
                                used_incremental = l.reused_fns > 0;
                                l
                            }
                            Err(diags) => {
                                let cat = highest_category(&diags);
                                if matches!(
                                    cat,
                                    ResultCategory::Cancelled
                                        | ResultCategory::ResourceLimit
                                        | ResultCategory::InfraError
                                ) {
                                    return stop_types_error_cold(
                                        report,
                                        cat,
                                        diags,
                                        start,
                                        #[cfg(feature = "ide")]
                                        &mut meta,
                                        #[cfg(feature = "ide")]
                                        &mut captured_idx,
                                        #[cfg(feature = "ide")]
                                        false,
                                    );
                                }
                                #[cfg(feature = "ide")]
                                if exact_incremental_error {
                                    return stop_types_error_cold(
                                        report,
                                        cat,
                                        diags,
                                        start,
                                        &mut meta,
                                        &mut captured_idx,
                                        true,
                                    );
                                }
                                // Fail-closed: run a fresh lowering for exact diagnostics.
                                // Only treat this as an incremental candidate rejection (and purge
                                // the baseline) when the fresh build succeeds; genuine user type
                                // errors must NOT destroy a valid baseline.
                                #[cfg(feature = "ide")]
                                {
                                    captured_idx = None;
                                }
                                let fresh_obs_ctx =
                                    obs_enabled.then(|| zil_typeck::ObservedContext {
                                        file_ids: &file_ids,
                                        text_fps: &text_fps,
                                        coherence_fps: &curr_coherence_fps,
                                        prev: None,
                                        suspend_summaries: curr_suspend_summaries.as_ref(),
                                    });
                                match lower_program_for_session(
                                    &mod_inputs,
                                    typeck_limits,
                                    Some(&mut ct),
                                    None,
                                    fresh_obs_ctx,
                                    &options.cancellation,
                                    #[cfg(feature = "ide")]
                                    &sem_inputs,
                                    #[cfg(feature = "ide")]
                                    None,
                                    #[cfg(feature = "ide")]
                                    &mut captured_idx,
                                    #[cfg(feature = "ide")]
                                    None,
                                    #[cfg(feature = "ide")]
                                    &mut meta,
                                    #[cfg(feature = "ide")]
                                    consistency_check,
                                ) {
                                    Ok(l) => {
                                        report.candidate_rejections += 1;
                                        report.full_fallback_rebuilds += 1;
                                        report.fallback_reason =
                                            Some("incremental_typeck_error".to_string());
                                        semantic_cache_poisoned = true;
                                        self.purge_incremental_state(
                                            None,
                                            inc_scope_key,
                                            options.semantic_cache.as_deref(),
                                        );
                                        l
                                    }
                                    Err(diags) => {
                                        let fcat = highest_category(&diags);
                                        return stop_types_error_cold(
                                            report,
                                            fcat,
                                            diags,
                                            start,
                                            #[cfg(feature = "ide")]
                                            &mut meta,
                                            #[cfg(feature = "ide")]
                                            &mut captured_idx,
                                            #[cfg(feature = "ide")]
                                            true,
                                        );
                                    }
                                }
                            }
                        }
                    } else {
                        let fresh_obs_ctx = obs_enabled.then(|| zil_typeck::ObservedContext {
                            file_ids: &file_ids,
                            text_fps: &text_fps,
                            coherence_fps: &curr_coherence_fps,
                            prev: None,
                            suspend_summaries: curr_suspend_summaries.as_ref(),
                        });
                        match lower_program_for_session(
                            &mod_inputs,
                            typeck_limits,
                            Some(&mut ct),
                            None,
                            fresh_obs_ctx,
                            &options.cancellation,
                            #[cfg(feature = "ide")]
                            &sem_inputs,
                            #[cfg(feature = "ide")]
                            None,
                            #[cfg(feature = "ide")]
                            &mut captured_idx,
                            #[cfg(feature = "ide")]
                            None,
                            #[cfg(feature = "ide")]
                            &mut meta,
                            #[cfg(feature = "ide")]
                            consistency_check,
                        ) {
                            Ok(l) => l,
                            Err(diags) => {
                                let fcat = highest_category(&diags);
                                return stop_types_error_cold(
                                    report,
                                    fcat,
                                    diags,
                                    start,
                                    #[cfg(feature = "ide")]
                                    &mut meta,
                                    #[cfg(feature = "ide")]
                                    &mut captured_idx,
                                    #[cfg(feature = "ide")]
                                    true,
                                );
                            }
                        }
                    }
                } else {
                    let fresh_obs_ctx = obs_enabled.then(|| zil_typeck::ObservedContext {
                        file_ids: &file_ids,
                        text_fps: &text_fps,
                        coherence_fps: &curr_coherence_fps,
                        prev: None,
                        suspend_summaries: curr_suspend_summaries.as_ref(),
                    });
                    match lower_program_for_session(
                        &mod_inputs,
                        typeck_limits,
                        Some(&mut ct),
                        None,
                        fresh_obs_ctx,
                        &options.cancellation,
                        #[cfg(feature = "ide")]
                        &sem_inputs,
                        #[cfg(feature = "ide")]
                        None,
                        #[cfg(feature = "ide")]
                        &mut captured_idx,
                        #[cfg(feature = "ide")]
                        None,
                        #[cfg(feature = "ide")]
                        &mut meta,
                        #[cfg(feature = "ide")]
                        consistency_check,
                    ) {
                        Ok(l) => l,
                        Err(diags) => {
                            let fcat = highest_category(&diags);
                            return stop_types_error_cold(
                                report,
                                fcat,
                                diags,
                                start,
                                #[cfg(feature = "ide")]
                                &mut meta,
                                #[cfg(feature = "ide")]
                                &mut captured_idx,
                                #[cfg(feature = "ide")]
                                true,
                            );
                        }
                    }
                };
                #[cfg(feature = "ide")]
                if let Some(m) = meta.as_deref_mut() {
                    m.frontend_stats.fn_infer_runs += lowered.inferred_fns;
                    if let Some(idx) = captured_idx.take() {
                        m.frontend_stats.index_builds += 1;
                        m.frontend_stats.index_reused_fns += idx.reused_fn_fragments;
                        m.frontend_stats.index_rebuilt_fns += idx.rebuilt_fn_fragments;
                        m.captured_semantic_index = Some(idx);
                    }
                }

                let types_ev = QueryEvent {
                    phase: Phase::Types,
                    disposition: QueryDisposition::Executed,
                };
                observer(&types_ev);
                report.query_events.push(types_ev);

                if options.cancellation.is_cancelled() {
                    return stop_cancelled(report, Phase::Types, start);
                }

                if options.stop_after <= Stage::Types {
                    report.reused_typeck_fns = lowered.reused_fns;
                    report.total_typeck_fns = lowered.total_root_fns;
                    report.incremental_reuse = lowered.incremental_stats;
                    report.phase = Phase::Types;
                    report.seconds = start.elapsed().as_secs_f64();
                    return FrontendResult::Stopped(report);
                }

                let mut lowered_mod = Arc::new(lowered.module);
                let mut smap_arc = Arc::new(lowered.source_map);
                let mut lowered_reused_fns = lowered.reused_fns;
                let mut lowered_total_root_fns = lowered.total_root_fns;
                let mut lowered_reused_certs = lowered.reused_certs;
                let mut lowered_incremental_stats = lowered.incremental_stats;
                let mut lowered_observed_baseline = lowered.observed_baseline;

                let mut fidelity = match verify_fidelity_shared_with_imports(
                    Arc::clone(&lowered_mod),
                    Arc::clone(&smap_arc),
                    &ast_pairs,
                    &fidelity_imports,
                ) {
                    Ok(f) => f,
                    Err(e) => {
                        if used_incremental {
                            if options.cancellation.is_cancelled() {
                                return stop_cancelled(report, Phase::Verify, start);
                            }
                            // Fail-closed fallback: purge baseline and re-lower freshly.
                            used_incremental = false;
                            #[cfg(feature = "ide")]
                            if let Some(m) = meta.as_deref_mut() {
                                m.captured_semantic_index = None;
                            }
                            report.candidate_rejections += 1;
                            report.full_fallback_rebuilds += 1;
                            report.fallback_reason =
                                Some(format!("fidelity_mismatch:{:?}", e.reason));
                            semantic_cache_poisoned = true;
                            self.purge_incremental_state(
                                None,
                                inc_scope_key,
                                options.semantic_cache.as_deref(),
                            );
                            let fresh_obs_ctx = obs_enabled.then(|| zil_typeck::ObservedContext {
                                file_ids: &file_ids,
                                text_fps: &text_fps,
                                coherence_fps: &curr_coherence_fps,
                                prev: None,
                                suspend_summaries: curr_suspend_summaries.as_ref(),
                            });
                            let fresh = match zil_typeck::lower_program_with_observed_and_cancel(
                                &mod_inputs,
                                typeck_limits,
                                Some(&mut ct),
                                None,
                                fresh_obs_ctx,
                                Some(&options.cancellation),
                            ) {
                                Ok(l) => l,
                                Err(diags) => {
                                    report.phase = Phase::Types;
                                    report.status = highest_category(&diags);
                                    report.diagnostics = diags;
                                    report.seconds = start.elapsed().as_secs_f64();
                                    return FrontendResult::Stopped(report);
                                }
                            };
                            lowered_mod = Arc::new(fresh.module);
                            smap_arc = Arc::new(fresh.source_map);
                            lowered_reused_fns = fresh.reused_fns;
                            lowered_total_root_fns = fresh.total_root_fns;
                            lowered_reused_certs = fresh.reused_certs;
                            lowered_incremental_stats = fresh.incremental_stats;
                            lowered_observed_baseline = fresh.observed_baseline;
                            if options.cancellation.is_cancelled() {
                                return stop_cancelled(report, Phase::Verify, start);
                            }
                            match verify_fidelity_shared_with_imports(
                                Arc::clone(&lowered_mod),
                                Arc::clone(&smap_arc),
                                &ast_pairs,
                                &fidelity_imports,
                            ) {
                                Ok(f2) => f2,
                                Err(e2) => {
                                    report.phase = Phase::Verify;
                                    report.status = ResultCategory::SafeReject;
                                    report.diagnostics.push(Diagnostic::error(
                                        Phase::Verify,
                                        "E-SOURCE-FIDELITY",
                                        None,
                                        format!(
                                            "fidelity check failed in {:?}: {}",
                                            e2.function, e2.reason
                                        ),
                                    ));
                                    report.seconds = start.elapsed().as_secs_f64();
                                    return FrontendResult::Stopped(report);
                                }
                            }
                        } else {
                            report.phase = Phase::Verify;
                            report.status = ResultCategory::SafeReject;
                            report.diagnostics.push(Diagnostic::error(
                                Phase::Verify,
                                "E-SOURCE-FIDELITY",
                                None,
                                format!("fidelity check failed in {:?}: {}", e.function, e.reason),
                            ));
                            report.seconds = start.elapsed().as_secs_f64();
                            return FrontendResult::Stopped(report);
                        }
                    }
                };

                #[cfg(feature = "ide")]
                if let Some(m) = meta.as_deref_mut()
                    && let Err(abort) = maybe_publish_post_typeck_early_cold(
                        m,
                        &options.cancellation,
                        consistency_check,
                    )
                {
                    return stop_early_publish_abort(report, Phase::Types, start, abort);
                }

                // Fast-Path C: reuse pre-remapped candidate certificates from `lowered_reused_certs`
                // (immune to `FnId`/`TyTable` shifts across edits!) and optionally consult the
                // in-memory `SessionCertCache` for any remaining unchanged functions.
                let cert_cache = semantic_cache::SessionCertCache::new(&self.fn_cert_cache);
                let use_cert_cache =
                    !semantic_cache_poisoned && !self.semantic_snapshots.is_empty();
                if use_cert_cache
                    && self.fn_cert_cache.read().is_ok_and(|g| g.is_empty())
                    && let Some(prev) = self.semantic_snapshots.back()
                {
                    zil_solve::seed_certificate_cache(&prev.module, &prev.cert, &cert_cache);
                }

                if options.cancellation.is_cancelled() {
                    return stop_cancelled(report, Phase::Analyze, start);
                }

                let solve_res = zil_solve::solve_module_with_prebuilt_cache_and_cancel(
                    &lowered_mod,
                    SolveBudget {
                        steps: analysis_steps,
                    },
                    &lowered_reused_certs,
                    if use_cert_cache {
                        Some(&cert_cache)
                    } else {
                        None
                    },
                    Some(&options.cancellation),
                );

                let (mut cert, mut cert_hits) = match solve_res {
                    Ok(pair) => pair,
                    Err(e) => {
                        let (cat, diag) = classify_solve_errors(&e);
                        if matches!(
                            cat,
                            ResultCategory::Cancelled
                                | ResultCategory::ResourceLimit
                                | ResultCategory::InfraError
                        ) {
                            report.phase = Phase::Analyze;
                            report.status = cat;
                            report.diagnostics.push(diag);
                            report.seconds = start.elapsed().as_secs_f64();
                            return FrontendResult::Stopped(report);
                        }
                        if used_incremental {
                            if options.cancellation.is_cancelled() {
                                return stop_cancelled(report, Phase::Analyze, start);
                            }
                            used_incremental = false;
                            #[cfg(feature = "ide")]
                            if let Some(m) = meta.as_deref_mut() {
                                m.captured_semantic_index = None;
                            }
                            let fresh_obs_ctx = obs_enabled.then(|| zil_typeck::ObservedContext {
                                file_ids: &file_ids,
                                text_fps: &text_fps,
                                coherence_fps: &curr_coherence_fps,
                                prev: None,
                                suspend_summaries: curr_suspend_summaries.as_ref(),
                            });
                            let fresh = match zil_typeck::lower_program_with_observed_and_cancel(
                                &mod_inputs,
                                typeck_limits,
                                Some(&mut ct),
                                None,
                                fresh_obs_ctx,
                                Some(&options.cancellation),
                            ) {
                                Ok(l) => l,
                                Err(diags) => {
                                    let cat = highest_category(&diags);
                                    if !matches!(
                                        cat,
                                        ResultCategory::Cancelled
                                            | ResultCategory::ResourceLimit
                                            | ResultCategory::InfraError
                                    ) {
                                        // Incremental lowering succeeded yet fresh lowering errored:
                                        // purge the divergent baseline fail-closed.
                                        report.candidate_rejections += 1;
                                        report.full_fallback_rebuilds += 1;
                                        report.fallback_reason =
                                            Some("incremental_diverged_typeck".to_string());
                                        self.purge_incremental_state(
                                            None,
                                            inc_scope_key,
                                            options.semantic_cache.as_deref(),
                                        );
                                    }
                                    report.phase = Phase::Types;
                                    report.status = cat;
                                    report.diagnostics = diags;
                                    report.seconds = start.elapsed().as_secs_f64();
                                    return FrontendResult::Stopped(report);
                                }
                            };
                            lowered_mod = Arc::new(fresh.module);
                            smap_arc = Arc::new(fresh.source_map);
                            lowered_reused_fns = fresh.reused_fns;
                            lowered_total_root_fns = fresh.total_root_fns;
                            lowered_incremental_stats = fresh.incremental_stats;
                            lowered_observed_baseline = fresh.observed_baseline;
                            if options.cancellation.is_cancelled() {
                                return stop_cancelled(report, Phase::Analyze, start);
                            }
                            fidelity = match verify_fidelity_shared_with_imports(
                                Arc::clone(&lowered_mod),
                                Arc::clone(&smap_arc),
                                &ast_pairs,
                                &fidelity_imports,
                            ) {
                                Ok(f) => f,
                                Err(ef) => {
                                    report.candidate_rejections += 1;
                                    report.full_fallback_rebuilds += 1;
                                    report.fallback_reason =
                                        Some("incremental_diverged_fidelity".to_string());
                                    self.purge_incremental_state(
                                        None,
                                        inc_scope_key,
                                        options.semantic_cache.as_deref(),
                                    );
                                    report.phase = Phase::Verify;
                                    report.status = ResultCategory::SafeReject;
                                    report.diagnostics.push(Diagnostic::error(
                                        Phase::Verify,
                                        "E-SOURCE-FIDELITY",
                                        None,
                                        format!(
                                            "fidelity check failed in {:?}: {}",
                                            ef.function, ef.reason
                                        ),
                                    ));
                                    report.seconds = start.elapsed().as_secs_f64();
                                    return FrontendResult::Stopped(report);
                                }
                            };
                            match zil_solve::solve_module_with_prebuilt_cache_and_cancel(
                                &lowered_mod,
                                SolveBudget {
                                    steps: analysis_steps,
                                },
                                &[],
                                None,
                                Some(&options.cancellation),
                            ) {
                                Ok((fresh_cert, _)) => {
                                    // Fresh build solved cleanly while the incremental candidate failed:
                                    // purge the defective baseline and record the fallback.
                                    report.candidate_rejections += 1;
                                    report.full_fallback_rebuilds += 1;
                                    report.fallback_reason =
                                        Some("solver_rejected_incremental".to_string());
                                    self.purge_incremental_state(
                                        None,
                                        inc_scope_key,
                                        options.semantic_cache.as_deref(),
                                    );
                                    (fresh_cert, 0)
                                }
                                Err(se) => {
                                    // Genuine safety rejection or limit/cancel on the user's edited
                                    // program; preserve the previous verified baseline so fixing the
                                    // error still reuses it.
                                    return stop_solve_errors_cold(
                                        report,
                                        &se,
                                        &lowered_mod,
                                        &smap_arc,
                                        &ast_pairs,
                                        start,
                                    );
                                }
                            }
                        } else {
                            return stop_solve_errors_cold(
                                report,
                                &e,
                                &lowered_mod,
                                &smap_arc,
                                &ast_pairs,
                                start,
                            );
                        }
                    }
                };

                let analyze_ev = QueryEvent {
                    phase: Phase::Analyze,
                    disposition: QueryDisposition::Executed,
                };
                observer(&analyze_ev);
                report.query_events.push(analyze_ev);

                if options.cancellation.is_cancelled() {
                    return stop_cancelled(report, Phase::Analyze, start);
                }

                if options.stop_after <= Stage::Analyze {
                    report.reused_typeck_fns = lowered_reused_fns;
                    report.total_typeck_fns = lowered_total_root_fns;
                    report.reused_cert_fns = cert_hits;
                    report.incremental_reuse = lowered_incremental_stats;
                    report.phase = Phase::Analyze;
                    report.seconds = start.elapsed().as_secs_f64();
                    return FrontendResult::Stopped(report);
                }

                if options.cancellation.is_cancelled() {
                    return stop_cancelled(report, Phase::Verify, start);
                }
                if let Some(m) = meta.as_deref_mut() {
                    m.set_phase(ActiveVerifyPhase::Layer1Verify);
                }
                report.verification_attempts += 1;
                let verified = match check_module_shared_for_target_with_cancel(
                    Arc::clone(&lowered_mod),
                    &cert,
                    resolved_target,
                    CheckBudget {
                        steps: analysis_steps,
                    },
                    Some(&options.cancellation),
                ) {
                    Ok(v) => {
                        report.verification_runs += 1;
                        v
                    }
                    Err(e) => {
                        let (cat, diag) = classify_check_error(&e);
                        if matches!(
                            cat,
                            ResultCategory::Cancelled
                                | ResultCategory::ResourceLimit
                                | ResultCategory::InfraError
                        ) {
                            report.phase = Phase::Verify;
                            report.status = cat;
                            report.diagnostics.push(diag);
                            report.seconds = start.elapsed().as_secs_f64();
                            return FrontendResult::Stopped(report);
                        }
                        if cert_hits > 0 || used_incremental {
                            if options.cancellation.is_cancelled() {
                                return stop_cancelled(report, Phase::Verify, start);
                            }
                            if let Ok(mut g) = self.fn_cert_cache.write() {
                                g.clear();
                            }
                            let (fresh_mod, fresh_meta) = if used_incremental {
                                #[cfg(feature = "ide")]
                                if let Some(m) = meta.as_deref_mut() {
                                    m.captured_semantic_index = None;
                                }
                                let fresh_obs_ctx =
                                    obs_enabled.then(|| zil_typeck::ObservedContext {
                                        file_ids: &file_ids,
                                        text_fps: &text_fps,
                                        coherence_fps: &curr_coherence_fps,
                                        prev: None,
                                        suspend_summaries: curr_suspend_summaries.as_ref(),
                                    });
                                let fresh = match zil_typeck::lower_program_with_observed_and_cancel(
                                    &mod_inputs,
                                    typeck_limits,
                                    Some(&mut ct),
                                    None,
                                    fresh_obs_ctx,
                                    Some(&options.cancellation),
                                ) {
                                    Ok(l) => l,
                                    Err(diags) => {
                                        let cat = highest_category(&diags);
                                        if !matches!(
                                            cat,
                                            ResultCategory::Cancelled
                                                | ResultCategory::ResourceLimit
                                                | ResultCategory::InfraError
                                        ) {
                                            // Incremental lowering + solve succeeded yet fresh lowering
                                            // errored: purge the corrupted baseline fail-closed.
                                            report.candidate_rejections += 1;
                                            report.full_fallback_rebuilds += 1;
                                            report.fallback_reason =
                                                Some("incremental_diverged_typeck".to_string());
                                            self.purge_incremental_state(
                                                None,
                                                inc_scope_key,
                                                options.semantic_cache.as_deref(),
                                            );
                                        }
                                        report.phase = Phase::Types;
                                        report.status = cat;
                                        report.diagnostics = diags;
                                        report.seconds = start.elapsed().as_secs_f64();
                                        return FrontendResult::Stopped(report);
                                    }
                                };
                                if options.cancellation.is_cancelled() {
                                    return stop_cancelled(report, Phase::Verify, start);
                                }
                                let fresh_mod_arc = Arc::new(fresh.module);
                                let fresh_smap_arc = Arc::new(fresh.source_map);
                                let fresh_fidelity = match verify_fidelity_shared_with_imports(
                                    Arc::clone(&fresh_mod_arc),
                                    Arc::clone(&fresh_smap_arc),
                                    &ast_pairs,
                                    &fidelity_imports,
                                ) {
                                    Ok(f) => f,
                                    Err(ef) => {
                                        report.candidate_rejections += 1;
                                        report.full_fallback_rebuilds += 1;
                                        report.fallback_reason =
                                            Some("incremental_diverged_fidelity".to_string());
                                        self.purge_incremental_state(
                                            None,
                                            inc_scope_key,
                                            options.semantic_cache.as_deref(),
                                        );
                                        report.phase = Phase::Verify;
                                        report.status = ResultCategory::SafeReject;
                                        report.diagnostics.push(Diagnostic::error(
                                            Phase::Verify,
                                            "E-SOURCE-FIDELITY",
                                            None,
                                            format!(
                                                "fidelity check failed in {:?}: {}",
                                                ef.function, ef.reason
                                            ),
                                        ));
                                        report.seconds = start.elapsed().as_secs_f64();
                                        return FrontendResult::Stopped(report);
                                    }
                                };
                                (
                                    fresh_mod_arc,
                                    Some((
                                        fresh_smap_arc,
                                        fresh_fidelity,
                                        fresh.total_root_fns,
                                        fresh.incremental_stats,
                                        fresh.observed_baseline,
                                    )),
                                )
                            } else {
                                (Arc::clone(&lowered_mod), None)
                            };
                            cert_hits = 0;
                            match zil_solve::solve_module_with_prebuilt_cache_and_cancel(
                                &fresh_mod,
                                SolveBudget {
                                    steps: analysis_steps,
                                },
                                &[],
                                None,
                                Some(&options.cancellation),
                            ) {
                                Ok((fresh_cert, _)) => {
                                    cert = fresh_cert;
                                    if options.cancellation.is_cancelled() {
                                        return stop_cancelled(report, Phase::Verify, start);
                                    }
                                    if let Some(m) = &meta {
                                        m.set_phase(ActiveVerifyPhase::Layer1Verify);
                                    }
                                    report.verification_attempts += 1;
                                    match check_module_shared_for_target_with_cancel(
                                        fresh_mod,
                                        &cert,
                                        resolved_target,
                                        CheckBudget {
                                            steps: analysis_steps,
                                        },
                                        Some(&options.cancellation),
                                    ) {
                                        Ok(v) => {
                                            report.candidate_rejections += 1;
                                            if let Some((
                                                fresh_smap,
                                                fresh_fidelity,
                                                fresh_total,
                                                fresh_stats,
                                                fresh_obs,
                                            )) = fresh_meta
                                            {
                                                report.full_fallback_rebuilds += 1;
                                                report.fallback_reason = Some(
                                                    "checker_rejected_incremental".to_string(),
                                                );
                                                self.purge_incremental_state(
                                                    None,
                                                    inc_scope_key,
                                                    options.semantic_cache.as_deref(),
                                                );
                                                smap_arc = fresh_smap;
                                                fidelity = fresh_fidelity;
                                                lowered_reused_fns = 0;
                                                lowered_total_root_fns = fresh_total;
                                                lowered_incremental_stats = fresh_stats;
                                                lowered_observed_baseline = fresh_obs;
                                            } else {
                                                report.fallback_reason =
                                                    Some("cert_cache_rejected".to_string());
                                            }
                                            report.verification_runs += 1;
                                            v
                                        }
                                        Err(e2) => {
                                            let (cat2, diag2) = classify_check_error(&e2);
                                            report.phase = Phase::Verify;
                                            report.status = cat2;
                                            report.diagnostics.push(diag2);
                                            report.seconds = start.elapsed().as_secs_f64();
                                            return FrontendResult::Stopped(report);
                                        }
                                    }
                                }
                                Err(se) => {
                                    let (cat2, _) = classify_solve_errors(&se);
                                    if !matches!(
                                        cat2,
                                        ResultCategory::Cancelled
                                            | ResultCategory::ResourceLimit
                                            | ResultCategory::InfraError
                                    ) {
                                        // `solve_module_with_prebuilt_and_cache` succeeded earlier, yet
                                        // fresh `solve_module` rejected: a cached/prebuilt cert masked a
                                        // real safety error, so purge the defective baseline fail-closed.
                                        report.candidate_rejections += 1;
                                        if used_incremental {
                                            report.full_fallback_rebuilds += 1;
                                            report.fallback_reason = Some(
                                                "incremental_forged_cert_masked_solver_error"
                                                    .to_string(),
                                            );
                                            self.purge_incremental_state(
                                                None,
                                                inc_scope_key,
                                                options.semantic_cache.as_deref(),
                                            );
                                        } else {
                                            report.fallback_reason =
                                                Some("cert_cache_masked_solver_error".to_string());
                                        }
                                    }
                                    let smap_ref = fresh_meta
                                        .as_ref()
                                        .map(|(sm, _, _, _, _)| sm.as_ref())
                                        .unwrap_or(smap_arc.as_ref());
                                    return stop_solve_errors_cold(
                                        report, &se, &fresh_mod, smap_ref, &ast_pairs, start,
                                    );
                                }
                            }
                        } else {
                            report.phase = Phase::Verify;
                            report.status = cat;
                            report.diagnostics.push(diag);
                            report.seconds = start.elapsed().as_secs_f64();
                            return FrontendResult::Stopped(report);
                        }
                    }
                };

                if options.cancellation.is_cancelled() {
                    return stop_cancelled(report, Phase::Verify, start);
                }
                if let Some(check_consistent) = consistency_check
                    && let Err(err) = check_consistent()
                {
                    return stop_input_consistency(report, Phase::Verify, start, err);
                }

                let entries =
                    match verify_entries_with_fidelity(&verified, &fidelity, root_mod_path) {
                        Ok(table) => table,
                        Err(ef) => {
                            report.phase = Phase::Verify;
                            report.status = ResultCategory::SafeReject;
                            report.diagnostics.push(Diagnostic::error(
                                Phase::Verify,
                                "E-SOURCE-FIDELITY",
                                None,
                                format!(
                                    "fidelity check failed in {:?}: {}",
                                    ef.function, ef.reason
                                ),
                            ));
                            report.seconds = start.elapsed().as_secs_f64();
                            return FrontendResult::Stopped(report);
                        }
                    };

                report.reused_typeck_fns = lowered_reused_fns;
                report.total_typeck_fns = lowered_total_root_fns;
                report.reused_cert_fns = cert_hits;
                report.incremental_reuse = lowered_incremental_stats;
                if lowered_reused_fns > 0 {
                    report.cache_hit = true;
                }

                let cert_arc = Arc::new(cert);
                if let Some(dir) = options.semantic_cache.as_deref() {
                    semantic_cache::write_disk_semantic_and_baseline(
                        dir,
                        program_sem_key,
                        inc_scope_key,
                        &curr_dep_records,
                        verified.module(),
                        &smap_arc,
                        &cert_arc,
                    );
                }
                // Populate in-memory session snapshot & observed-dependency graph for
                // subsequent resident/session compilations.
                let retained_smap = if self.capacity > 0 {
                    let smap_for_prog = retain_sources.then(|| Arc::clone(&smap_arc));
                    let next_obs_arc = lowered_observed_baseline.map(Arc::new);
                    if let Some(ref next_obs) = next_obs_arc {
                        self.sync_observed_graph_now(
                            inc_scope_key,
                            program_sem_key,
                            Arc::clone(next_obs),
                        );
                    } else {
                        self.mark_observed_graph_unavailable();
                    }
                    self.store_semantic_snapshot(
                        program_sem_key,
                        inc_scope_key,
                        Arc::from(curr_dep_records),
                        verified.shared_module(),
                        smap_arc,
                        cert_arc,
                        next_obs_arc,
                        #[cfg(feature = "ide")]
                        meta.as_deref()
                            .and_then(|m| m.captured_semantic_index.clone()),
                    );
                    smap_for_prog
                } else {
                    self.mark_observed_graph_unavailable();
                    retain_sources.then_some(smap_arc)
                };
                (verified, entries, retained_smap)
            };

            let verify_ev = QueryEvent {
                phase: Phase::Verify,
                disposition: QueryDisposition::Executed,
            };
            observer(&verify_ev);
            report.query_events.push(verify_ev);

            let Ok(deployment) =
                apply_deployment_check(&verified, &entries, resolved_target, options, &mut report)
            else {
                self.mark_observed_graph_unavailable();
                report.attach_diagnostic_snapshots(
                    loaded.iter().map(|m| (FileId(m.file_id), m.text.as_str())),
                );
                report.seconds = start.elapsed().as_secs_f64();
                return FrontendResult::Stopped(report);
            };

            if options.cancellation.is_cancelled() {
                self.mark_observed_graph_unavailable();
                report.phase = Phase::Verify;
                report.status = ResultCategory::Cancelled;
                report.diagnostics.push(Diagnostic::new(
                    Phase::Verify,
                    ResultCategory::Cancelled,
                    "E-CANCELLED",
                    "compilation cancelled",
                    None,
                ));
                report.seconds = start.elapsed().as_secs_f64();
                return FrontendResult::Stopped(report);
            }

            if !report.warnings.is_empty() {
                report.attach_diagnostic_snapshots(
                    loaded.iter().map(|m| (FileId(m.file_id), m.text.as_str())),
                );
            }

            let sources = if retain_sources {
                let modules = std::mem::take(&mut loaded)
                    .into_iter()
                    .enumerate()
                    .map(|(idx, m)| SourceModuleSnapshot {
                        logical_path: m.logical_path,
                        fs_path: m.fs_path,
                        file_id: FileId(m.file_id),
                        module_id: ModuleId(idx as u32),
                        fingerprint: m.fingerprint,
                        text: m.text,
                        ast: Arc::try_unwrap(m.ast).unwrap_or_else(|arc| (*arc).clone()),
                    })
                    .collect();
                Some(SourceSnapshot::new(modules, report.input_fingerprint))
            } else {
                None
            };

            let context = ContextKey::from_options(options);

            report.phase = Phase::Verify;
            report.seconds = start.elapsed().as_secs_f64();
            FrontendResult::Ready {
                program: Box::new(VerifiedProgram::new(
                    verified,
                    entries,
                    sources,
                    retained_smap,
                    context,
                    deployment,
                    program_sem_key,
                )),
                report,
            }
        })();
        if let FrontendResult::Stopped(report) | FrontendResult::Ready { report, .. } = &mut result
            && (!report.diagnostics.is_empty() || !report.warnings.is_empty())
        {
            report.attach_diagnostic_snapshots(
                loaded.iter().map(|m| (FileId(m.file_id), m.text.as_str())),
            );
        }
        result
    }
}

/// Resets build- and deployment-phase output fields on `report` so reusing the
/// same [`CompileReport`] across sequential [`build_verified`] calls never leaks
/// stale status, diagnostics, artifacts, receipts, or codegen summaries.
fn reset_report_for_build(report: &mut CompileReport) {
    report.status = ResultCategory::Success;
    report.phase = Phase::Verify;
    report.diagnostics.clear();
    report.commands.clear();
    report.native_codegen = None;
    report.wasm_receipt = None;
    report.async_capacity_report = None;
    report.disk_cache = DiskCacheStatus::Disabled;
    report.deployment_checks = 0;
    for key in ["wasm", "executable", "llvm", "async_capacity_report"] {
        report.artifacts.remove(key);
    }
}

/// Executes native/Wasm32 code generation and linking for an already-verified [`VerifiedProgram`]
/// without repeating Layer-1 parsing, typechecking, or safety verification.
///
/// The caller passes the [`CompileReport`] produced by [`CompilationSession::prepare_verified`]
/// (or a previously used report from the same [`VerifiedProgram`]). Every invocation resets
/// build-phase fields (`status`, `diagnostics`, `artifacts`, `commands`, `native_codegen`,
/// `wasm_receipt`, `async_capacity_report`, `deployment_checks`) so sequential builds with
/// different `--entry` values or alternating failures/successes remain completely isolated.
pub fn build_verified(
    program: &VerifiedProgram,
    options: &CompileOptions,
    report: &mut CompileReport,
) {
    reset_report_for_build(report);
    if options.cancellation.is_cancelled() {
        report.phase = Phase::Codegen;
        report.status = ResultCategory::Cancelled;
        report.diagnostics.push(Diagnostic::new(
            Phase::Codegen,
            ResultCategory::Cancelled,
            "E-CANCELLED",
            "compilation cancelled",
            None,
        ));
        return;
    }
    if options.profile == ExecutionProfile::Managed {
        report.phase = Phase::Codegen;
        report.status = ResultCategory::Unsupported;
        report.diagnostics.push(Diagnostic::new(
            Phase::Codegen,
            ResultCategory::Unsupported,
            "E-MANAGED-UNSUPPORTED",
            "managed execution profile is not implemented; only native profile is supported",
            None,
        ));
        return;
    }
    let resolved_target = match options.target.resolve() {
        Ok(t) => t,
        Err(err) => {
            let category = if err.unsupported {
                ResultCategory::Unsupported
            } else {
                ResultCategory::SafeReject
            };
            report.phase = Phase::Codegen;
            report.status = category;
            report.diagnostics.push(Diagnostic::new(
                Phase::Codegen,
                category,
                "E-TARGET-UNSUPPORTED",
                err.message,
                None,
            ));
            return;
        }
    };
    if ContextKey::from_options(options) != *program.context() {
        report.phase = Phase::Verify;
        report.status = ResultCategory::SafeReject;
        report.diagnostics.push(Diagnostic::error(
            Phase::Verify,
            "E-VERIFIED-CONTEXT-MISMATCH",
            None,
            "build_verified options do not match the VerifiedProgram verification context",
        ));
        return;
    }
    let Ok(deployment) = apply_deployment_check(
        program.verified_module(),
        program.entries(),
        resolved_target,
        options,
        report,
    ) else {
        return;
    };
    build_verified_module(
        program.verified_module(),
        deployment.no_heap_async_storage,
        deployment.wasm_entry,
        options,
        report,
    );
}

fn build_verified_module(
    verified: &VerifiedModule,
    no_heap_async_storage: Option<zil_base::NoHeapAsyncStoragePlan>,
    wasm_entry: Option<WasmEntryBuildSpec>,
    options: &CompileOptions,
    report: &mut CompileReport,
) {
    if options.backend == NativeBackend::LlvmApi && !cfg!(feature = "llvm-api") {
        report.phase = Phase::Codegen;
        report.status = ResultCategory::Unsupported;
        report.diagnostics.push(Diagnostic::new(
            Phase::Codegen,
            ResultCategory::Unsupported,
            "E-LLVM-API-UNAVAILABLE",
            "llvm-api backend is not enabled in this build",
            None,
        ));
        return;
    }
    let is_wasm32 = options
        .target
        .resolve()
        .is_ok_and(ResolvedTarget::is_wasm32);
    let out_path = options.output.clone().unwrap_or_else(|| {
        PathBuf::from(if is_wasm32 {
            "a.wasm"
        } else if options.target.triple.contains("windows") {
            "a.exe"
        } else {
            "a.out"
        })
    });
    let emit_ir_file = if is_wasm32 {
        options.emit_dir.is_some()
    } else {
        options.emit_dir.is_some() || options.object_cache.is_none()
    };
    match build_verified_body(
        verified,
        &BodyBuildOptions {
            output: out_path.clone(),
            optimization: options.optimization,
            backend: options.backend,
            target: options.target.clone(),
            windows: options.windows.clone(),
            clang: options.clang.clone(),
            wasm_ld: options.wasm_ld.clone(),
            wasm_entry,
            cancel: Some(options.cancellation.clone()),
            extra_c_sources: options.extra_c_sources.clone(),
            emit_c_main: true,
            entry: options.entry.clone(),
            test_harness: options.test_harness,
            codegen_units: options.codegen.units,
            codegen_jobs: options.codegen.jobs,
            object_cache: options.object_cache.clone(),
            object_cache_max_bytes: options.object_cache_max_bytes,
            emit_ir_file,
            no_heap_async_storage,
        },
    ) {
        Ok(built) => {
            report.phase = Phase::Codegen;
            report.status = ResultCategory::Success;
            report.commands = built.commands;
            if is_wasm32 {
                if let Some(receipt) = built.wasm_receipt {
                    if let Some(ir_path) = receipt.ir_path.clone() {
                        report.artifacts.insert("llvm".into(), ir_path);
                    }
                    report.wasm_receipt = Some(receipt);
                }
                report.artifacts.insert("wasm".into(), out_path);
            } else {
                if options.emit_dir.is_some()
                    || options.object_cache.is_none()
                    || options.backend == NativeBackend::Clang
                {
                    report.artifacts.insert("llvm".into(), built.ir_path);
                }
                report.artifacts.insert("executable".into(), out_path);
            }
            if options.object_cache.is_some() {
                report.disk_cache = if built.cache_misses == 0 && built.cache_hits > 0 {
                    DiskCacheStatus::Hit
                } else {
                    DiskCacheStatus::Rebuilt
                };
            }
            report.native_codegen = Some(CodegenSummary {
                backend: options.backend,
                object_reports: built.object_reports,
                requested_units: options.codegen.units,
                actual_units: built.actual_units,
                jobs: options.codegen.jobs,
                fallback: None,
                cache_hits: built.cache_hits,
                cache_misses: built.cache_misses,
                cache_evicted_entries: built.cache_evicted_entries,
                cache_evicted_bytes: built.cache_evicted_bytes,
                cache_evict_ns: built.cache_evict_ns,
                emit_ns: built.emit_ns,
                link_ns: built.link_ns,
                link_skipped: built.link_skipped,
            });
        }
        Err(e) => {
            report.phase = Phase::Codegen;
            let (category, code) = match e.kind {
                BodyBuildErrorKind::Unsupported => {
                    (ResultCategory::Unsupported, "E-TARGET-UNSUPPORTED")
                }
                BodyBuildErrorKind::Cancelled => (ResultCategory::Cancelled, "E-CANCELLED"),
                BodyBuildErrorKind::ResourceLimit => {
                    (ResultCategory::ResourceLimit, "E-CODEGEN-LIMIT")
                }
                BodyBuildErrorKind::InfraError => (ResultCategory::InfraError, "E-CODEGEN-INFRA"),
                BodyBuildErrorKind::SafeReject => (ResultCategory::SafeReject, "E-CODEGEN"),
            };
            report.status = category;
            report.diagnostics.push(Diagnostic::new(
                Phase::Codegen,
                category,
                code,
                e.message,
                None,
            ));
        }
    }
}

const EMBEDDED_STD_MODULES: &[(&str, &str)] = &[
    (
        "buffered_io",
        include_str!("../../../lib/std/buffered_io.zil"),
    ),
    ("cmp", include_str!("../../../lib/std/cmp.zil")),
    (
        "collections",
        include_str!("../../../lib/std/collections.zil"),
    ),
    ("env", include_str!("../../../lib/std/env.zil")),
    ("float", include_str!("../../../lib/std/float.zil")),
    ("fs", include_str!("../../../lib/std/fs.zil")),
    ("graph", include_str!("../../../lib/std/graph.zil")),
    (
        "i64_hash_map",
        include_str!("../../../lib/std/i64_hash_map.zil"),
    ),
    (
        "i64_hash_set",
        include_str!("../../../lib/std/i64_hash_set.zil"),
    ),
    ("int", include_str!("../../../lib/std/int.zil")),
    ("io", include_str!("../../../lib/std/io.zil")),
    ("iter", include_str!("../../../lib/std/iter.zil")),
    ("net", include_str!("../../../lib/std/net.zil")),
    (
        "owning_entries",
        include_str!("../../../lib/std/owning_entries.zil"),
    ),
    (
        "owning_hash_map",
        include_str!("../../../lib/std/owning_hash_map.zil"),
    ),
    (
        "owning_hash_set",
        include_str!("../../../lib/std/owning_hash_set.zil"),
    ),
    (
        "owning_map",
        include_str!("../../../lib/std/owning_map.zil"),
    ),
    ("path", include_str!("../../../lib/std/path.zil")),
    (
        "pod_hash_map",
        include_str!("../../../lib/std/pod_hash_map.zil"),
    ),
    (
        "pod_hash_set",
        include_str!("../../../lib/std/pod_hash_set.zil"),
    ),
    ("string", include_str!("../../../lib/std/string.zil")),
    (
        "string_map",
        include_str!("../../../lib/std/string_map.zil"),
    ),
    ("task", include_str!("../../../lib/std/task.zil")),
    ("text_edit", include_str!("../../../lib/std/text_edit.zil")),
    ("time", include_str!("../../../lib/std/time.zil")),
    ("ui_font", include_str!("../../../lib/std/ui_font.zil")),
    ("ui_input", include_str!("../../../lib/std/ui_input.zil")),
    ("ui_layout", include_str!("../../../lib/std/ui_layout.zil")),
    ("ui_raster", include_str!("../../../lib/std/ui_raster.zil")),
    ("ui_scene", include_str!("../../../lib/std/ui_scene.zil")),
    ("ui_widget", include_str!("../../../lib/std/ui_widget.zil")),
    ("utf8", include_str!("../../../lib/std/utf8.zil")),
];

const EMBEDDED_WINDOWS_STD_MODULES: &[(&str, &str)] = &[
    ("env", include_str!("../../../lib/std/windows/env.zil")),
    ("float", include_str!("../../../lib/std/windows/float.zil")),
    ("fs", include_str!("../../../lib/std/windows/fs.zil")),
    ("io", include_str!("../../../lib/std/windows/io.zil")),
    ("net", include_str!("../../../lib/std/windows/net.zil")),
    ("path", include_str!("../../../lib/std/windows/path.zil")),
    ("time", include_str!("../../../lib/std/windows/time.zil")),
];

fn embedded_std_source(
    subpath: &[String],
    target: &TargetProfile,
) -> Option<(String, &'static str)> {
    if subpath.len() != 1 {
        return None;
    }
    let name = subpath[0].as_str();
    if target.triple.contains("windows")
        && let Some((mod_name, text)) = EMBEDDED_WINDOWS_STD_MODULES
            .iter()
            .find(|(mod_name, _)| *mod_name == name)
    {
        return Some((format!("lib/std/{mod_name}.zil"), *text));
    }
    EMBEDDED_STD_MODULES
        .iter()
        .find(|(mod_name, _)| *mod_name == name)
        .map(|(mod_name, text)| (format!("lib/std/{mod_name}.zil"), *text))
}

fn validate_project_std_modules(
    project: &ProjectSources,
    target: &TargetProfile,
) -> Result<(), Diagnostic> {
    for (segments, mid) in &project.paths {
        if segments.first().map(String::as_str) != Some("std") {
            continue;
        }
        let unit = project.sources.iter().find(|s| s.module_id == *mid);
        let canonical = embedded_std_source(&segments[1..], target).map(|(_, text)| text);
        let matches = match (unit, canonical) {
            (Some(u), Some(c)) => u.text == c,
            _ => false,
        };
        if !matches {
            return Err(Diagnostic::error(
                Phase::Driver,
                "E-STD-RESERVED",
                None,
                format!(
                    "module `{}` is in the reserved `std` namespace and cannot be forged or overridden",
                    segments.join(".")
                ),
            ));
        }
    }
    for unit in &project.sources {
        let sub = if let Some(rest) = unit.path.strip_prefix("std.") {
            Some(rest.strip_suffix(".zil").unwrap_or(rest))
        } else if let Some(rest) = unit.path.strip_prefix("std/") {
            Some(rest.strip_suffix(".zil").unwrap_or(rest))
        } else if let Some(rest) = unit.path.strip_prefix("lib/std/") {
            Some(rest.strip_suffix(".zil").unwrap_or(rest))
        } else {
            None
        };
        if let Some(sub) = sub {
            let segs: Vec<String> = sub.split(['.', '/']).map(str::to_string).collect();
            let canonical = embedded_std_source(&segs, target).map(|(_, text)| text);
            if canonical != Some(unit.text.as_str()) {
                return Err(Diagnostic::error(
                    Phase::Driver,
                    "E-STD-RESERVED",
                    None,
                    format!(
                        "module `{}` is in the reserved `std` namespace and cannot be forged or overridden",
                        unit.path
                    ),
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn classify_solve_errors(
    errors: &[zil_solve::SolveError],
) -> (ResultCategory, Diagnostic) {
    if errors
        .iter()
        .any(|e| matches!(e, zil_solve::SolveError::Cancelled))
    {
        return (
            ResultCategory::Cancelled,
            Diagnostic::new(
                Phase::Analyze,
                ResultCategory::Cancelled,
                "E-CANCELLED",
                "compilation cancelled during safety analysis",
                None,
            ),
        );
    }
    if let Some(zil_solve::SolveError::ResourceLimit { function }) = errors
        .iter()
        .find(|e| matches!(e, zil_solve::SolveError::ResourceLimit { .. }))
    {
        return (
            ResultCategory::ResourceLimit,
            Diagnostic::limit(
                Phase::Analyze,
                format!("safety solver exhausted analysis step budget in {function:?}"),
                None,
            )
            .with_note(
                "increase the analysis budget via `--work-profile` or split the function into smaller helpers",
            ),
        );
    }
    (
        ResultCategory::SafeReject,
        Diagnostic::error(
            Phase::Analyze,
            "E-SAFETY-SOLVE",
            None,
            format!("solver rejected: {errors:?}"),
        ),
    )
}

pub(crate) fn classify_check_error(error: &zil_check::CheckError) -> (ResultCategory, Diagnostic) {
    match error.kind {
        zil_check::CheckErrorKind::Cancelled => (
            ResultCategory::Cancelled,
            Diagnostic::new(
                Phase::Verify,
                ResultCategory::Cancelled,
                "E-CANCELLED",
                "compilation cancelled during independent verification",
                None,
            ),
        ),
        zil_check::CheckErrorKind::ResourceLimit => (
            ResultCategory::ResourceLimit,
            Diagnostic::limit(
                Phase::Verify,
                format!(
                    "independent verifier exhausted verification step budget in {:?}",
                    error.function
                ),
                None,
            )
            .with_note(
                "increase the verification budget via `--work-profile` or simplify the function control flow",
            ),
        ),
        _ => (
            ResultCategory::SafeReject,
            Diagnostic::error(
                Phase::Verify,
                "E-SAFETY-CHECK",
                None,
                format!("checker rejected: {error:?}"),
            ),
        ),
    }
}

#[cold]
#[inline(never)]
fn stop_cancelled(mut report: CompileReport, phase: Phase, start: Instant) -> FrontendResult {
    report.phase = phase;
    report.status = ResultCategory::Cancelled;
    report.diagnostics.push(Diagnostic::new(
        phase,
        ResultCategory::Cancelled,
        "E-CANCELLED",
        "compilation cancelled",
        None,
    ));
    report.seconds = start.elapsed().as_secs_f64();
    FrontendResult::Stopped(report)
}

#[cold]
#[inline(never)]
fn stop_input_consistency(
    mut report: CompileReport,
    phase: Phase,
    start: Instant,
    err: InputConsistencyError,
) -> FrontendResult {
    let diag = err.into_diagnostic();
    report.phase = phase;
    report.status = diag.category;
    report.diagnostics = vec![diag];
    report.seconds = start.elapsed().as_secs_f64();
    FrontendResult::Stopped(report)
}

pub(crate) fn highest_category(diags: &[Diagnostic]) -> ResultCategory {
    if diags
        .iter()
        .any(|d| d.category == ResultCategory::Cancelled)
    {
        ResultCategory::Cancelled
    } else if diags
        .iter()
        .any(|d| d.category == ResultCategory::InfraError)
    {
        ResultCategory::InfraError
    } else if diags
        .iter()
        .any(|d| d.category == ResultCategory::ResourceLimit)
    {
        ResultCategory::ResourceLimit
    } else if diags
        .iter()
        .any(|d| d.category == ResultCategory::Unsupported)
    {
        ResultCategory::Unsupported
    } else {
        ResultCategory::SafeReject
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CanonicalModuleKey {
    Embedded(String),
    File(PathBuf),
}

pub(crate) fn rel_path_to_module_name(
    rel: &Path,
    canon_file: &Path,
    input: &dyn InputView,
) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for comp in rel.components() {
        let std::path::Component::Normal(os) = comp else {
            return None;
        };
        parts.push(os.to_str()?.to_owned());
    }
    let last = parts.last_mut()?;
    if let Some(stem) = last.strip_suffix(".zil") {
        *last = stem.to_owned();
    }
    if parts.len() >= 2 && parts.last().map(String::as_str) == Some("mod") {
        let sibling_zil = canon_file.parent().map(|dir| {
            let mut os = dir.as_os_str().to_os_string();
            os.push(".zil");
            PathBuf::from(os)
        });
        if sibling_zil.is_none_or(|p| !input.file_state(&input.canonicalize(&p)).exists()) {
            parts.pop();
        }
    }
    if parts.is_empty() || parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    Some(parts.join("."))
}

pub(crate) fn canonical_file_module_path(
    canon_file: &Path,
    root_entry: Option<&Path>,
    search_root: Option<&Path>,
    project: Option<&ProjectManifest>,
    fallback_imp_path: &[String],
    input: &dyn InputView,
) -> String {
    if root_entry == Some(canon_file) {
        return String::new();
    }
    if let Some(proj) = project
        && let Some(path) = proj.canonical_module_path(canon_file, input)
    {
        return path;
    }
    if let Some(root_dir) = search_root {
        let canon_root = input.canonicalize(root_dir);
        if let Ok(rel) = canon_file.strip_prefix(&canon_root)
            && let Some(path) = rel_path_to_module_name(rel, canon_file, input)
        {
            return path;
        }
    }
    fallback_imp_path.join(".")
}

pub(crate) enum ResolvedImportSource {
    Embedded {
        canonical_path: String,
        virtual_path: String,
        text: &'static str,
    },
    File(PathBuf),
}

/// Shared single-authority import resolution helper used by both
/// `prepare_verified_inner` and `semantic_query_snapshot` (E7.4).
pub(crate) fn resolve_import_target(
    imp_path: &[String],
    imp_span: Span,
    importer_path: Option<&Path>,
    search_root: Option<&Path>,
    options: &CompileOptions,
    input: &dyn InputView,
    probed_missing_paths: &mut BTreeSet<PathBuf>,
) -> Result<Option<ResolvedImportSource>, Diagnostic> {
    if imp_path.first().map(String::as_str) == Some("std") {
        let Some((virtual_path, text)) = embedded_std_source(&imp_path[1..], &options.target)
        else {
            return Ok(None);
        };
        if text.len() > options.limits.max_source_bytes {
            return Err(Diagnostic::limit(
                Phase::Parse,
                "source exceeds max_source_bytes limit",
                None,
            ));
        }
        return Ok(Some(ResolvedImportSource::Embedded {
            canonical_path: imp_path.join("."),
            virtual_path,
            text,
        }));
    }
    if let Some(proj) = options.project.as_deref()
        && let Some(imp_fs) = importer_path
    {
        let resolved = proj
            .resolve_with_input(imp_fs, imp_path, imp_span, input, probed_missing_paths)
            .ok();
        return Ok(resolved.map(ResolvedImportSource::File));
    }
    if let Some(root_dir) = search_root {
        let resolved = project::resolve_file_module_with_input(
            root_dir,
            imp_path,
            imp_span,
            input,
            probed_missing_paths,
        )
        .ok();
        return Ok(resolved.map(ResolvedImportSource::File));
    }
    Ok(None)
}

#[derive(Default)]
struct DiagnosisMeta<'h, 'f> {
    #[cfg_attr(not(feature = "ide"), allow(dead_code))]
    entry: PathBuf,
    #[cfg_attr(not(feature = "ide"), allow(dead_code))]
    revision: u64,
    sources: BTreeMap<FileId, SourceIdentity>,
    probed_missing_paths: BTreeSet<PathBuf>,
    #[cfg(feature = "ide")]
    captured_semantic_index: Option<Arc<zil_typeck::semantic_index::SemanticIndex>>,
    #[cfg(feature = "ide")]
    frontend_stats: semantic_query::SessionFrontendStats,
    #[cfg(feature = "ide")]
    early_published_fp: Option<Fingerprint>,
    #[cfg(feature = "ide")]
    on_snapshot: Option<&'h mut (dyn FnMut(Arc<SemanticQuerySnapshot>) + 'f)>,
    #[cfg(not(feature = "ide"))]
    _marker: std::marker::PhantomData<(&'h (), &'f ())>,
    phase_tracker: Option<VerifyPhaseTracker>,
}

impl DiagnosisMeta<'_, '_> {
    #[cold]
    #[inline(never)]
    fn set_phase(&self, phase: ActiveVerifyPhase) {
        if let Some(tracker) = &self.phase_tracker {
            tracker.set(phase);
        }
    }

    #[cfg(feature = "ide")]
    #[cold]
    #[inline(never)]
    fn publish_early_typed(
        &mut self,
        index: Arc<zil_typeck::semantic_index::SemanticIndex>,
        observations: Arc<RecordedObservations>,
    ) {
        if !index.is_type_clean || self.on_snapshot.is_none() {
            return;
        }
        let snap_fp = compute_diagnosis_snapshot_fp(
            &self.entry,
            self.revision,
            &self.sources,
            &self.probed_missing_paths,
        );
        let snap = semantic_query::build_semantic_query_snapshot(
            self.entry.clone(),
            self.revision,
            snap_fp,
            SemanticQueryStatus::TypedUnverified,
            self.sources.clone(),
            self.probed_missing_paths.clone(),
            Vec::new(),
            observations,
            index,
        );
        self.early_published_fp = Some(snap_fp);
        self.set_phase(ActiveVerifyPhase::PostTypeck);
        if let Some(hook) = self.on_snapshot.as_deref_mut() {
            hook(snap);
        }
    }
}

#[cfg(feature = "ide")]
#[cold]
#[inline(never)]
fn record_partial_capture_cold(
    meta: &mut DiagnosisMeta<'_, '_>,
    captured: &mut Option<Arc<zil_typeck::semantic_index::SemanticIndex>>,
) {
    if let Some(idx) = captured.take() {
        meta.frontend_stats.tolerant_fn_infer_runs += idx.tolerant_inferred_fns;
        meta.frontend_stats.index_builds += 1;
        meta.frontend_stats.index_reused_fns += idx.reused_fn_fragments;
        meta.frontend_stats.index_rebuilt_fns += idx.rebuilt_fn_fragments;
        meta.captured_semantic_index = Some(idx);
    }
}

#[cfg(feature = "ide")]
#[cold]
#[inline(never)]
fn try_early_publish_cold(
    meta: &mut Option<&mut DiagnosisMeta<'_, '_>>,
    idx: Arc<zil_typeck::semantic_index::SemanticIndex>,
    cancel: &CancellationToken,
    consistency_check: Option<
        &dyn Fn() -> Result<Arc<RecordedObservations>, InputConsistencyError>,
    >,
) {
    if cancel.is_cancelled() {
        return;
    }
    let early_obs = if let Some(check_consistent) = consistency_check {
        match check_consistent() {
            Ok(obs) => obs,
            Err(_) => return,
        }
    } else {
        Arc::new(RecordedObservations::default())
    };
    if cancel.is_cancelled() {
        return;
    }
    if let Some(m) = meta.as_deref_mut() {
        m.publish_early_typed(idx, early_obs);
    }
}

#[cfg(feature = "ide")]
enum EarlyPublishAbort {
    Cancelled,
    InputConsistency(InputConsistencyError),
}

#[cfg(feature = "ide")]
#[cold]
#[inline(never)]
fn maybe_publish_fast_path_a_early_cold(
    meta: &mut DiagnosisMeta<'_, '_>,
    cand_scope_matches: bool,
    cand_sem_idx: &Option<Arc<zil_typeck::semantic_index::SemanticIndex>>,
    cancel: &CancellationToken,
    consistency_check: Option<
        &dyn Fn() -> Result<Arc<RecordedObservations>, InputConsistencyError>,
    >,
) -> Result<(), EarlyPublishAbort> {
    if meta.on_snapshot.is_some()
        && cand_scope_matches
        && let Some(idx) = cand_sem_idx.as_ref()
    {
        if cancel.is_cancelled() {
            return Err(EarlyPublishAbort::Cancelled);
        }
        let early_obs = if let Some(check_consistent) = consistency_check {
            check_consistent().map_err(EarlyPublishAbort::InputConsistency)?
        } else {
            Arc::new(RecordedObservations::default())
        };
        if cancel.is_cancelled() {
            return Err(EarlyPublishAbort::Cancelled);
        }
        meta.publish_early_typed(Arc::clone(idx), early_obs);
    }
    meta.set_phase(ActiveVerifyPhase::Layer1Verify);
    Ok(())
}

#[cfg(feature = "ide")]
#[cold]
#[inline(never)]
fn maybe_publish_post_typeck_early_cold(
    meta: &mut DiagnosisMeta<'_, '_>,
    cancel: &CancellationToken,
    consistency_check: Option<
        &dyn Fn() -> Result<Arc<RecordedObservations>, InputConsistencyError>,
    >,
) -> Result<(), EarlyPublishAbort> {
    if meta.on_snapshot.is_none() || meta.early_published_fp.is_some() {
        return Ok(());
    }
    let Some(idx) = meta.captured_semantic_index.clone() else {
        return Ok(());
    };
    if cancel.is_cancelled() {
        return Err(EarlyPublishAbort::Cancelled);
    }
    let early_obs = if let Some(check_consistent) = consistency_check {
        check_consistent().map_err(EarlyPublishAbort::InputConsistency)?
    } else {
        Arc::new(RecordedObservations::default())
    };
    if cancel.is_cancelled() {
        return Err(EarlyPublishAbort::Cancelled);
    }
    meta.publish_early_typed(idx, early_obs);
    Ok(())
}

#[cfg(feature = "ide")]
#[cold]
#[inline(never)]
fn stop_early_publish_abort(
    report: CompileReport,
    phase: Phase,
    start: Instant,
    abort: EarlyPublishAbort,
) -> FrontendResult {
    match abort {
        EarlyPublishAbort::Cancelled => stop_cancelled(report, phase, start),
        EarlyPublishAbort::InputConsistency(err) => {
            stop_input_consistency(report, phase, start, err)
        }
    }
}

#[cold]
#[inline(never)]
fn stop_solve_errors_cold(
    mut report: CompileReport,
    errors: &[zil_solve::SolveError],
    module: &zil_ir::body::Module,
    source_map: &zil_ir::body::SourceMap,
    ast_pairs: &[(&str, &zil_syntax::ast::Module)],
    start: Instant,
) -> FrontendResult {
    let (cat, diags) = safety_diag::format_solve_errors(errors, module, source_map, ast_pairs);
    report.phase = Phase::Analyze;
    report.status = cat;
    report.diagnostics.extend(diags);
    report.seconds = start.elapsed().as_secs_f64();
    FrontendResult::Stopped(report)
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn stop_types_error_cold(
    mut report: CompileReport,
    cat: ResultCategory,
    diags: Vec<Diagnostic>,
    start: Instant,
    #[cfg(feature = "ide")] meta: &mut Option<&mut DiagnosisMeta<'_, '_>>,
    #[cfg(feature = "ide")] captured: &mut Option<Arc<zil_typeck::semantic_index::SemanticIndex>>,
    #[cfg(feature = "ide")] record_partial: bool,
) -> FrontendResult {
    #[cfg(feature = "ide")]
    if record_partial
        && !matches!(
            cat,
            ResultCategory::Cancelled | ResultCategory::ResourceLimit | ResultCategory::InfraError
        )
        && let Some(m) = meta.as_deref_mut()
    {
        record_partial_capture_cold(m, captured);
    }
    report.phase = Phase::Types;
    report.status = cat;
    report.diagnostics = diags;
    report.seconds = start.elapsed().as_secs_f64();
    FrontendResult::Stopped(report)
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn lower_program_for_session<'a>(
    mod_inputs: &[zil_typeck::ModuleInput<'a>],
    typeck_limits: zil_typeck::Limits,
    ct: Option<&mut dyn zil_typeck::ConstEvaluator>,
    baseline: Option<zil_typeck::IncrementalBaseline<'_>>,
    obs_ctx: Option<zil_typeck::ObservedContext<'_>>,
    cancel: &CancellationToken,
    #[cfg(feature = "ide")] sem_inputs: &[zil_typeck::semantic_index::SemanticModuleInput<'a>],
    #[cfg(feature = "ide")] prev_index: Option<&zil_typeck::semantic_index::SemanticIndex>,
    #[cfg(feature = "ide")] captured_idx: &mut Option<
        Arc<zil_typeck::semantic_index::SemanticIndex>,
    >,
    #[cfg(feature = "ide")] exact_incremental_error: Option<&mut bool>,
    #[cfg(feature = "ide")] meta: &mut Option<&mut DiagnosisMeta<'_, '_>>,
    #[cfg(feature = "ide")] consistency_check: Option<
        &dyn Fn() -> Result<Arc<RecordedObservations>, InputConsistencyError>,
    >,
) -> Result<zil_typeck::Lowered, Vec<Diagnostic>> {
    #[cfg(feature = "ide")]
    {
        if sem_inputs.is_empty() {
            return zil_typeck::lower_program_with_semantic_capture(
                mod_inputs,
                typeck_limits,
                ct,
                baseline,
                obs_ctx,
                Some(cancel),
                None,
            );
        }
        lower_program_with_ide_capture_cold(
            mod_inputs,
            typeck_limits,
            ct,
            baseline,
            obs_ctx,
            cancel,
            sem_inputs,
            prev_index,
            captured_idx,
            exact_incremental_error,
            meta,
            consistency_check,
        )
    }
    #[cfg(not(feature = "ide"))]
    {
        zil_typeck::lower_program_with_observed_and_cancel(
            mod_inputs,
            typeck_limits,
            ct,
            baseline,
            obs_ctx,
            Some(cancel),
        )
    }
}

#[cfg(feature = "ide")]
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn lower_program_with_ide_capture_cold<'a>(
    mod_inputs: &[zil_typeck::ModuleInput<'a>],
    typeck_limits: zil_typeck::Limits,
    ct: Option<&mut dyn zil_typeck::ConstEvaluator>,
    baseline: Option<zil_typeck::IncrementalBaseline<'_>>,
    obs_ctx: Option<zil_typeck::ObservedContext<'_>>,
    cancel: &CancellationToken,
    sem_inputs: &[zil_typeck::semantic_index::SemanticModuleInput<'a>],
    prev_index: Option<&zil_typeck::semantic_index::SemanticIndex>,
    captured_idx: &mut Option<Arc<zil_typeck::semantic_index::SemanticIndex>>,
    exact_incremental_error: Option<&mut bool>,
    meta: &mut Option<&mut DiagnosisMeta<'_, '_>>,
    consistency_check: Option<
        &dyn Fn() -> Result<Arc<RecordedObservations>, InputConsistencyError>,
    >,
) -> Result<zil_typeck::Lowered, Vec<Diagnostic>> {
    let has_hook = meta.as_deref().is_some_and(|m| m.on_snapshot.is_some());
    let mut early_hook = |idx: Arc<zil_typeck::semantic_index::SemanticIndex>| {
        try_early_publish_cold(meta, idx, cancel, consistency_check);
    };
    let capture = Some(zil_typeck::SemanticCaptureInput {
        modules: sem_inputs,
        prev_index,
        out: captured_idx,
        exact_incremental_error,
        on_early_index: has_hook.then_some(&mut early_hook as &mut dyn FnMut(_)),
    });
    zil_typeck::lower_program_with_semantic_capture(
        mod_inputs,
        typeck_limits,
        ct,
        baseline,
        obs_ctx,
        Some(cancel),
        capture,
    )
}

fn classify_diagnostic_coverage(
    outcome: DiagnosticOutcome,
    report: &CompileReport,
    requested_stop: Stage,
    sources: &BTreeMap<FileId, SourceIdentity>,
) -> DiagnosticCoverage {
    match outcome {
        DiagnosticOutcome::Cancelled
        | DiagnosticOutcome::ResourceLimit
        | DiagnosticOutcome::InternalError => DiagnosticCoverage::NonCommittable,
        DiagnosticOutcome::Unsupported => DiagnosticCoverage::PartialReplacement,
        DiagnosticOutcome::Success => {
            if requested_stop >= Stage::Verify && report.phase == Phase::Verify {
                DiagnosticCoverage::FullReplacement
            } else {
                DiagnosticCoverage::PartialReplacement
            }
        }
        DiagnosticOutcome::SemanticReject => {
            let all_located = !report.diagnostics.is_empty()
                && report
                    .diagnostics
                    .iter()
                    .all(|d| d.span.is_some_and(|s| sources.contains_key(&s.file)));
            if requested_stop >= Stage::Verify && report.phase != Phase::Parse && all_located {
                DiagnosticCoverage::FullReplacement
            } else {
                DiagnosticCoverage::PartialReplacement
            }
        }
    }
}

fn compute_diagnosis_snapshot_fp(
    entry: &Path,
    revision: u64,
    sources: &BTreeMap<FileId, SourceIdentity>,
    probed_missing_paths: &BTreeSet<PathBuf>,
) -> Fingerprint {
    let mut h = zil_base::FingerprintBuilder::new();
    h.update(b"zil.driver.diagnosis.snapshot.v1\0");
    h.update(&revision.to_le_bytes());
    h.update(entry.to_string_lossy().as_bytes());
    h.update(b"\0");
    for (fid, src) in sources {
        h.update(&fid.0.to_le_bytes());
        h.update(src.path.to_string_lossy().as_bytes());
        h.update(b"\0");
        h.update(&src.fingerprint.0);
    }
    h.update(b"missing\0");
    for p in probed_missing_paths {
        h.update(p.to_string_lossy().as_bytes());
        h.update(b"\0");
    }
    h.digest()
}

fn read_source_unit(
    path: &Path,
    file_id: FileId,
    module_id: ModuleId,
    limits: &Limits,
) -> Result<SourceUnit, Diagnostic> {
    let mut file = File::open(path).map_err(|e| {
        Diagnostic::error(
            Phase::Driver,
            "E-IO",
            None,
            format!("failed to open {}: {e}", path.display()),
        )
    })?;
    let mut bytes = Vec::new();
    let max = limits.max_source_bytes.saturating_add(1);
    file.by_ref()
        .take(max as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| {
            Diagnostic::error(
                Phase::Driver,
                "E-IO",
                None,
                format!("failed to read {}: {e}", path.display()),
            )
        })?;
    if bytes.len() > limits.max_source_bytes {
        return Err(Diagnostic::limit(
            Phase::Parse,
            "source exceeds max_source_bytes limit",
            None,
        ));
    }
    let text = String::from_utf8(bytes).map_err(|_| {
        Diagnostic::error(
            Phase::Parse,
            "E-UTF8",
            None,
            format!("{} is not valid UTF-8", path.display()),
        )
    })?;
    Ok(SourceUnit::new(
        file_id,
        module_id,
        path.to_string_lossy().into_owned(),
        text,
    ))
}

fn mod_node_key(scope_key: Fingerprint, path: &str) -> zil_db::NodeKey {
    zil_db::NodeKey::new(
        zil_db::DefKey::module(path),
        zil_db::QueryKind::ModuleExports,
        scope_key,
    )
}

fn fn_node_key(scope_key: Fingerprint, mod_path: &str, canonical_name: &str) -> zil_db::NodeKey {
    zil_db::NodeKey::new(
        zil_db::DefKey::symbol(mod_path, "val", "fn", canonical_name),
        zil_db::QueryKind::FnBody,
        scope_key,
    )
}

fn hash_observed_spans(spans: &[zil_base::Span]) -> Fingerprint {
    use zil_base::FingerprintBuilder;
    let mut h = FingerprintBuilder::new();
    h.update(b"ZIL-SPANS-V1\0");
    h.update(&(spans.len() as u64).to_le_bytes());
    for sp in spans {
        h.update(&sp.file.0.to_le_bytes());
        h.update(&(sp.start as u64).to_le_bytes());
        h.update(&(sp.end as u64).to_le_bytes());
    }
    h.digest()
}

fn publish_observed_module_node(
    graph: &mut zil_db::ObservedGraph<Fingerprint>,
    scope_key: Fingerprint,
    mpath: &str,
    mrec: &zil_typeck::ModuleObservedRecord,
) -> zil_db::PublishDiff {
    use zil_base::FingerprintBuilder;
    use zil_db::Dimension;

    let mut dims = [None; Dimension::COUNT];
    let mut nv_h = FingerprintBuilder::new();
    nv_h.update(b"ZIL-MOD-NV-V1\0");
    nv_h.update(&(mrec.pub_fn_names.len() as u64).to_le_bytes());
    for name in &mrec.pub_fn_names {
        nv_h.update(&(name.len() as u64).to_le_bytes());
        nv_h.update(name.as_bytes());
    }
    dims[Dimension::NameVisibility.index()] = Some(nv_h.digest());
    dims[Dimension::LayoutAbi.index()] = Some(mrec.coherence_fp);
    dims[Dimension::BuildInputs.index()] = Some(mrec.non_fn_items_fp);
    dims[Dimension::SourcePositions.index()] = Some(mrec.text_fp);
    let key = mod_node_key(scope_key, mpath);
    graph.publish_dims_with_completeness(
        key,
        mrec.text_fp,
        Some(mrec.non_fn_items_fp),
        dims,
        Vec::new(),
        true,
    )
}

fn publish_observed_fn_node(
    graph: &mut zil_db::ObservedGraph<Fingerprint>,
    scope_key: Fingerprint,
    curr: &zil_typeck::ObservedBaseline,
    fname: &str,
    frec: &zil_typeck::FnObservedRecord,
) {
    use zil_base::FingerprintBuilder;
    use zil_db::{Dimension, EdgeRecorder};

    let mut dims = [None; Dimension::COUNT];
    let nv_fp = {
        let mut h = FingerprintBuilder::new();
        h.update(b"ZIL-FN-NV-V1\0");
        h.update(&[u8::from(frec.public)]);
        h.update(fname.as_bytes());
        h.digest()
    };
    dims[Dimension::NameVisibility.index()] = Some(nv_fp);
    dims[Dimension::Signature.index()] = Some(frec.sig_fp);
    dims[Dimension::Effects.index()] = Some(frec.effect_fp);
    dims[Dimension::Implementation.index()] = Some(frec.runtime_ast_fp);
    dims[Dimension::SourcePositions.index()] = Some(hash_observed_spans(&frec.spans));

    let est_edges = 2
        + frec.deps.imported_mods_touched.len()
        + frec.resolved_fn_deps.len() * 2
        + frec.deps.qualified_reads.len();
    let mut recorder = EdgeRecorder::with_capacity(est_edges);
    // Record enclosing module coherence + non-fn dependency.
    if let Some(mrec) = curr.modules.get(&frec.module_path) {
        let mk = mod_node_key(scope_key, &frec.module_path);
        recorder.record(mk.clone(), Dimension::LayoutAbi, mrec.coherence_fp);
        recorder.record(mk, Dimension::BuildInputs, mrec.non_fn_items_fp);
    }
    // Record touched imported modules' non-fn items.
    for tgt in &frec.deps.imported_mods_touched {
        let mk = mod_node_key(scope_key, tgt);
        if let Some(mrec) = curr.modules.get(tgt) {
            recorder.record(mk, Dimension::BuildInputs, mrec.non_fn_items_fp);
        } else {
            recorder.record_negative(mk, Dimension::BuildInputs);
        }
    }
    // Publish resolved producer function & method edges directly from typeck facts.
    for dep in &frec.resolved_fn_deps {
        let fk = fn_node_key(scope_key, &dep.producer_module, &dep.producer_name);
        if let Some(callee) = curr.fns.get(dep.producer_name.as_str()) {
            recorder.record(fk.clone(), Dimension::Signature, callee.sig_fp);
            if dep.observes_implementation || callee.is_generic_or_ct_or_inline {
                recorder.record(fk.clone(), Dimension::Effects, callee.effect_fp);
                recorder.record(fk, Dimension::Implementation, callee.runtime_ast_fp);
            } else {
                recorder.record(fk, Dimension::Effects, callee.effect_fp);
            }
        } else {
            recorder.record_negative(fk, Dimension::NameVisibility);
        }
    }
    // Record negative lookup tombstones (or module text deps for generic/CT top fns)
    // for qualified symbol reads not resolved to a concrete root in `curr.fns`.
    for (tgt_mod, sym) in &frec.deps.qualified_reads {
        let canon = if tgt_mod.is_empty() {
            sym.clone()
        } else {
            format!("{tgt_mod}.{sym}")
        };
        if curr.fns.contains_key(canon.as_str()) {
            continue;
        }
        if let Some(mrec) = curr.modules.get(tgt_mod)
            && mrec.top_fns.contains_key(sym)
        {
            let mk = mod_node_key(scope_key, tgt_mod);
            recorder.record(mk, Dimension::SourcePositions, mrec.text_fp);
        } else {
            let fk = fn_node_key(scope_key, tgt_mod, &canon);
            recorder.record_negative(fk, Dimension::NameVisibility);
        }
    }

    let key = fn_node_key(scope_key, &frec.module_path, fname);
    graph.publish_dims_with_completeness(
        key,
        frec.runtime_ast_fp,
        Some(frec.effect_fp),
        dims,
        recorder.finish(),
        frec.edges_complete,
    );
}

fn module_observed_record_graph_eq(
    a: &zil_typeck::ModuleObservedRecord,
    b: &zil_typeck::ModuleObservedRecord,
) -> bool {
    a.text_fp == b.text_fp
        && a.coherence_fp == b.coherence_fp
        && a.non_fn_items_fp == b.non_fn_items_fp
        && a.pub_fn_names == b.pub_fn_names
        && a.top_fns.len() == b.top_fns.len()
        && a.top_fns.keys().eq(b.top_fns.keys())
}

fn fn_observed_record_graph_eq(
    a: &zil_typeck::FnObservedRecord,
    b: &zil_typeck::FnObservedRecord,
) -> bool {
    a.module_path == b.module_path
        && a.public == b.public
        && a.is_generic_or_ct_or_inline == b.is_generic_or_ct_or_inline
        && a.sig_fp == b.sig_fp
        && a.effect_fp == b.effect_fp
        && a.runtime_ast_fp == b.runtime_ast_fp
        && a.edges_complete == b.edges_complete
        && (Arc::ptr_eq(&a.spans, &b.spans) || a.spans == b.spans)
        && (Arc::ptr_eq(&a.deps, &b.deps)
            || (a.deps.imported_mods_touched == b.deps.imported_mods_touched
                && a.deps.qualified_reads == b.deps.qualified_reads))
        && a.resolved_fn_deps == b.resolved_fn_deps
}

/// Synchronizes `ObservedGraph` directly from `zil-typeck`'s verified
/// `ObservedBaseline` on every successful revision without deferred batch replay:
/// - On initial publication, scope switch, or recovery from an unavailable graph
///   (`prev.is_none()`), performs a clean full publication.
/// - On incremental revisions (`prev.is_some()`), tombstones deleted definitions
///   and republishes only changed modules, changed functions, and reverse-index
///   consumers whose observed producer dimension or lookup existence changed
///   (changed-node hashing/publishing is proportional to changed + affected nodes;
///   unchanged live Layer-1 nodes still advance `verified_at` via an `O(|V|)`
///   metadata sweep in `refresh_live_layer1_verified_at`, whose elimination is
///   scheduled separately) — producing a graph bit-for-bit identical to full
///   per-revision publication on every revision.
fn sync_observed_graph(
    graph: &mut zil_db::ObservedGraph<Fingerprint>,
    scope_key: Fingerprint,
    snapshot_key: Fingerprint,
    prev: Option<&zil_typeck::ObservedBaseline>,
    curr: &zil_typeck::ObservedBaseline,
) {
    use std::collections::BTreeSet;
    use zil_db::{Dimension, QueryKind, tombstone_fingerprint};

    let Some(p) = prev.filter(|_| graph.is_available()) else {
        // Switching scopes or recovering from an unavailable/uninitialized graph:
        // start from a clean slate so no nodes from another scope can linger.
        graph.clear();
        let _rev = graph.advance_revision();
        for (mpath, mrec) in &curr.modules {
            let _ = publish_observed_module_node(graph, scope_key, mpath, mrec);
        }
        for (fname, frec) in &curr.fns {
            publish_observed_fn_node(graph, scope_key, curr, fname, frec);
        }
        graph.bind_snapshot(snapshot_key);
        return;
    };

    let _rev = graph.advance_revision();
    let mut dirty_fns: BTreeSet<Arc<str>> = BTreeSet::new();
    let collect_fn_consumers = |graph: &zil_db::ObservedGraph<Fingerprint>,
                                producer: &zil_db::NodeKey,
                                dim: Dimension,
                                dirty: &mut BTreeSet<Arc<str>>| {
        graph.for_each_consumer(producer, dim, |consumer| {
            if consumer.context == scope_key
                && consumer.kind == QueryKind::FnBody
                && let Some((fname, _)) = curr.fns.get_key_value(consumer.def.name.as_str())
            {
                dirty.insert(Arc::clone(fname));
            }
        });
    };
    let collect_diff_consumers = |diff: &zil_db::PublishDiff, dirty: &mut BTreeSet<Arc<str>>| {
        for consumer in &diff.affected_consumers {
            if consumer.context == scope_key
                && consumer.kind == QueryKind::FnBody
                && let Some((fname, _)) = curr.fns.get_key_value(consumer.def.name.as_str())
            {
                dirty.insert(Arc::clone(fname));
            }
        }
    };

    // 1. Tombstone removed modules and mark consumers observing them dirty.
    for mpath in p.modules.keys() {
        if !curr.modules.contains_key(mpath) {
            let diff =
                graph.publish_tombstone(mod_node_key(scope_key, mpath), tombstone_fingerprint());
            collect_diff_consumers(&diff, &mut dirty_fns);
        }
    }

    // 2. Republish only added or modified modules and mark their affected consumers dirty.
    for (mpath, cm) in &curr.modules {
        let pm = p.modules.get(mpath);
        if let Some(prev_mod) = pm
            && (Arc::ptr_eq(prev_mod, cm) || module_observed_record_graph_eq(prev_mod, cm))
        {
            continue;
        }
        let diff = publish_observed_module_node(graph, scope_key, mpath, cm);
        collect_diff_consumers(&diff, &mut dirty_fns);
        // Handle negative-lookup transitions when generic/CT `top_fns` names are added or removed.
        for sym in cm.top_fns.keys() {
            if pm.is_none_or(|prev_mod| !prev_mod.top_fns.contains_key(sym)) {
                let canon = if mpath.is_empty() {
                    sym.clone()
                } else {
                    format!("{mpath}.{sym}")
                };
                let fk = fn_node_key(scope_key, mpath, &canon);
                collect_fn_consumers(graph, &fk, Dimension::NameVisibility, &mut dirty_fns);
            }
        }
        if let Some(prev_mod) = pm {
            let removed_any_top_fn = prev_mod
                .top_fns
                .keys()
                .any(|sym| !cm.top_fns.contains_key(sym));
            if removed_any_top_fn {
                let mk = mod_node_key(scope_key, mpath);
                collect_fn_consumers(graph, &mk, Dimension::SourcePositions, &mut dirty_fns);
            }
        }
    }

    // 3. Tombstone removed (or relocated) functions and mark their consumers dirty.
    for (fname, prec) in &p.fns {
        let relocated_or_removed = match curr.fns.get(fname) {
            None => true,
            Some(crec) => crec.module_path != prec.module_path,
        };
        if relocated_or_removed {
            let diff = graph.publish_tombstone(
                fn_node_key(scope_key, &prec.module_path, fname),
                tombstone_fingerprint(),
            );
            collect_diff_consumers(&diff, &mut dirty_fns);
        }
    }

    // 4. Identify added or modified functions and collect their reverse-index consumers.
    for (fname, crec) in &curr.fns {
        if let Some(prec) = p.fns.get(fname) {
            if Arc::ptr_eq(prec, crec) || fn_observed_record_graph_eq(prec, crec) {
                continue;
            }
            dirty_fns.insert(Arc::clone(fname));
            let fk = fn_node_key(scope_key, &crec.module_path, fname);
            if prec.sig_fp != crec.sig_fp
                || prec.is_generic_or_ct_or_inline != crec.is_generic_or_ct_or_inline
            {
                collect_fn_consumers(graph, &fk, Dimension::Signature, &mut dirty_fns);
            }
            if prec.effect_fp != crec.effect_fp {
                collect_fn_consumers(graph, &fk, Dimension::Effects, &mut dirty_fns);
            }
            if prec.runtime_ast_fp != crec.runtime_ast_fp {
                collect_fn_consumers(graph, &fk, Dimension::Implementation, &mut dirty_fns);
            }
            if prec.public != crec.public || prec.module_path != crec.module_path {
                collect_fn_consumers(graph, &fk, Dimension::NameVisibility, &mut dirty_fns);
            }
        } else {
            // Newly created (or recreated after tombstone) function: wake any consumers
            // that previously held a negative lookup or stale edge on this node.
            dirty_fns.insert(Arc::clone(fname));
            let fk = fn_node_key(scope_key, &crec.module_path, fname);
            for dim in [
                Dimension::NameVisibility,
                Dimension::Signature,
                Dimension::Effects,
                Dimension::Implementation,
            ] {
                collect_fn_consumers(graph, &fk, dim, &mut dirty_fns);
            }
        }
    }

    // 5. Republish only the dirty functions (edges read directly from `curr`, so
    //    publication is independent of iteration order).
    for fname in &dirty_fns {
        if let Some(frec) = curr.fns.get(fname) {
            publish_observed_fn_node(graph, scope_key, curr, fname, frec);
        }
    }

    // 6. Refresh `verified_at` on unchanged live Layer-1 nodes in place.
    graph.refresh_live_layer1_verified_at(scope_key);
    graph.bind_snapshot(snapshot_key);
}

#[cfg(test)]
fn sync_observed_graph_full_reference(
    graph: &mut zil_db::ObservedGraph<Fingerprint>,
    scope_key: Fingerprint,
    snapshot_key: Fingerprint,
    prev: Option<&zil_typeck::ObservedBaseline>,
    curr: &zil_typeck::ObservedBaseline,
) {
    use zil_db::tombstone_fingerprint;

    if prev.is_none() || !graph.is_available() {
        graph.clear();
    }
    let _rev = graph.advance_revision();
    if let Some(p) = prev {
        for mpath in p.modules.keys() {
            if !curr.modules.contains_key(mpath) {
                let _ = graph
                    .publish_tombstone(mod_node_key(scope_key, mpath), tombstone_fingerprint());
            }
        }
        for (fname, prec) in &p.fns {
            if !curr.fns.contains_key(fname)
                || curr
                    .fns
                    .get(fname)
                    .is_some_and(|c| c.module_path != prec.module_path)
            {
                let _ = graph.publish_tombstone(
                    fn_node_key(scope_key, &prec.module_path, fname),
                    tombstone_fingerprint(),
                );
            }
        }
    }
    for (mpath, mrec) in &curr.modules {
        let _ = publish_observed_module_node(graph, scope_key, mpath, mrec);
    }
    for (fname, frec) in &curr.fns {
        publish_observed_fn_node(graph, scope_key, curr, fname, frec);
    }
    graph.bind_snapshot(snapshot_key);
}

pub fn compile_source(source: &SourceUnit, options: &CompileOptions) -> CompileReport {
    CompilationSession::ephemeral().compile_source_with_observer(source, options, &mut |_| {})
}

pub fn compile_path(path: &Path, options: &CompileOptions) -> CompileReport {
    CompilationSession::ephemeral().compile_path(path, options)
}

pub fn compile_project(project: &ProjectSources, options: &CompileOptions) -> CompileReport {
    let telemetry = zil_base::telemetry::InvocationScope::begin();
    let mut report = compile_project_inner(project, options);
    let counts = telemetry.elapsed();
    report.prover_calls = counts.prover_calls;
    report.external_solver_invocations = counts.external_solver_invocations;
    report
}

fn compile_project_inner(project: &ProjectSources, options: &CompileOptions) -> CompileReport {
    let Some(entry) = project
        .sources
        .iter()
        .find(|s| s.module_id == project.entry)
    else {
        return CompileReport {
            status: ResultCategory::SafeReject,
            phase: Phase::Driver,
            diagnostics: vec![Diagnostic::error(
                Phase::Driver,
                "E-PROJECT-ENTRY",
                None,
                "project entry module missing",
            )],
            warnings: Vec::new(),
            artifacts: BTreeMap::new(),
            input_fingerprint: Fingerprint::ZERO,
            seconds: 0.0,
            cache_hit: false,
            commands: Vec::new(),
            native_codegen: None,
            disk_cache: DiskCacheStatus::Disabled,
            query_events: Vec::new(),
            verification_runs: 0,
            verification_attempts: 0,
            candidate_rejections: 0,
            deployment_checks: 0,
            full_fallback_rebuilds: 0,
            prover_calls: 0,
            external_solver_invocations: 0,
            reused_typeck_fns: 0,
            total_typeck_fns: 0,
            reused_cert_fns: 0,
            incremental_reuse: zil_typeck::IncrementalReuseStats::default(),
            fallback_reason: None,
            source_files: BTreeMap::new(),
            source_snapshots: BTreeMap::new(),
            async_capacity_report: None,
            wasm_receipt: None,
        };
    };
    let start = Instant::now();
    let mut report = CompileReport::new(entry);
    for s in &project.sources {
        report.source_files.insert(s.file_id, s.path.clone());
    }
    let resolved_target = match options.target.resolve() {
        Ok(t) => t,
        Err(err) => {
            let category = if err.unsupported {
                ResultCategory::Unsupported
            } else {
                ResultCategory::SafeReject
            };
            report.status = category;
            report.phase = Phase::Driver;
            report.diagnostics.push(Diagnostic::new(
                Phase::Driver,
                category,
                "E-TARGET-UNSUPPORTED",
                err.message,
                None,
            ));
            report.seconds = start.elapsed().as_secs_f64();
            return report;
        }
    };
    if let Err(diag) = validate_project_std_modules(project, &options.target) {
        report.status = diag.category;
        report.phase = diag.phase;
        report.diagnostics = vec![diag];
        report.attach_diagnostic_snapshots(
            project.sources.iter().map(|s| (s.file_id, s.text.as_str())),
        );
        report.seconds = start.elapsed().as_secs_f64();
        return report;
    }
    let inputs: Vec<(&str, &str)> = project
        .sources
        .iter()
        .map(|s| (s.path.as_str(), s.text.as_str()))
        .collect();
    match body_pipeline::verify_body_program_for_target_counted(
        &inputs,
        resolved_target,
        &mut report.verification_attempts,
    ) {
        Ok((verified, entries)) => {
            report.verification_runs += 1;
            report.phase = Phase::Verify;
            let Ok(deployment) =
                apply_deployment_check(&verified, &entries, resolved_target, options, &mut report)
            else {
                report.attach_diagnostic_snapshots(
                    project.sources.iter().map(|s| (s.file_id, s.text.as_str())),
                );
                report.seconds = start.elapsed().as_secs_f64();
                return report;
            };
            if options.stop_after >= Stage::Build {
                build_verified_module(
                    &verified,
                    deployment.no_heap_async_storage,
                    deployment.wasm_entry,
                    options,
                    &mut report,
                );
            }
        }
        Err(e) => {
            report.phase = e.phase;
            report.status = if e.diagnostics.is_empty() {
                ResultCategory::SafeReject
            } else {
                highest_category(&e.diagnostics)
            };
            report.diagnostics = if e.diagnostics.is_empty() {
                vec![Diagnostic::error(e.phase, "E-VERIFY", None, e.message)]
            } else {
                e.diagnostics
            };
        }
    }
    if !report.diagnostics.is_empty() || !report.warnings.is_empty() {
        report.attach_diagnostic_snapshots(
            project.sources.iter().map(|s| (s.file_id, s.text.as_str())),
        );
    }
    report.seconds = start.elapsed().as_secs_f64();
    report
}

/// Discovers `#[test]` functions and legacy zero-argument non-generic `test_*` functions in `path`.
pub fn discover_tests(path: &Path, options: &CompileOptions) -> CompileResult<Vec<String>> {
    discover_tests_report(path, options).map_err(|report| report.diagnostics)
}

fn has_test_attr(attrs: &[zil_syntax::ast::Attribute]) -> bool {
    attrs.iter().any(|attr| attr.path.as_slice() == ["test"])
}

/// Discovers `#[test]` functions and legacy zero-argument non-generic `test_*` functions in
/// `path`, returning a full `CompileReport` with file identity and immutable source snapshots
/// when reading, parsing, or `#[test]` signature validation fails.
pub fn discover_tests_report(
    path: &Path,
    options: &CompileOptions,
) -> Result<Vec<String>, CompileReport> {
    let start = Instant::now();
    let source = match read_source_unit(path, FileId(0), ModuleId(0), &options.limits) {
        Ok(source) => source,
        Err(diag) => {
            return Err(CompileReport {
                status: diag.category,
                phase: diag.phase,
                diagnostics: vec![diag],
                warnings: Vec::new(),
                artifacts: BTreeMap::new(),
                input_fingerprint: Fingerprint::ZERO,
                seconds: start.elapsed().as_secs_f64(),
                cache_hit: false,
                commands: Vec::new(),
                native_codegen: None,
                disk_cache: DiskCacheStatus::Disabled,
                query_events: Vec::new(),
                verification_runs: 0,
                verification_attempts: 0,
                candidate_rejections: 0,
                deployment_checks: 0,
                full_fallback_rebuilds: 0,
                prover_calls: 0,
                external_solver_invocations: 0,
                reused_typeck_fns: 0,
                total_typeck_fns: 0,
                reused_cert_fns: 0,
                incremental_reuse: zil_typeck::IncrementalReuseStats::default(),
                fallback_reason: None,
                source_files: BTreeMap::from([(FileId(0), path.to_string_lossy().into_owned())]),
                source_snapshots: BTreeMap::new(),
                async_capacity_report: None,
                wasm_receipt: None,
            });
        }
    };
    let ast = match parse_with_limits(&source, &options.limits).into_result() {
        Ok(ast) => ast,
        Err(diags) => {
            let mut report = CompileReport::new(&source);
            report.phase = Phase::Parse;
            report.status = highest_category(&diags);
            report.diagnostics = diags;
            report.attach_diagnostic_snapshots([(source.file_id, source.text.as_str())]);
            report.seconds = start.elapsed().as_secs_f64();
            return Err(report);
        }
    };
    let mut names = Vec::new();
    let mut seen = BTreeSet::new();
    let mut signature_errors = Vec::new();
    for item in &ast.items {
        match &item.kind {
            zil_syntax::ast::ItemKind::Function(f) => {
                if has_test_attr(&item.attributes) {
                    let mut invalid = false;
                    if matches!(f.body, zil_syntax::ast::FunctionBody::Declaration) {
                        signature_errors.push(Diagnostic::error(
                            Phase::Driver,
                            "E-TEST-SIGNATURE",
                            Some(f.span),
                            format!("`#[test]` function `{}` must have a body", f.name),
                        ));
                        invalid = true;
                    }
                    if !f.params.is_empty() {
                        signature_errors.push(Diagnostic::error(
                            Phase::Driver,
                            "E-TEST-SIGNATURE",
                            Some(f.span),
                            format!("`#[test]` function `{}` must take no parameters", f.name),
                        ));
                        invalid = true;
                    }
                    if !f.generics.is_empty() {
                        signature_errors.push(Diagnostic::error(
                            Phase::Driver,
                            "E-TEST-SIGNATURE",
                            Some(f.span),
                            format!(
                                "`#[test]` function `{}` cannot have generic parameters",
                                f.name
                            ),
                        ));
                        invalid = true;
                    }
                    if !invalid && seen.insert(f.name.clone()) {
                        names.push(f.name.clone());
                    }
                } else if f.name.starts_with("test_")
                    && f.params.is_empty()
                    && f.generics.is_empty()
                    && !matches!(f.body, zil_syntax::ast::FunctionBody::Declaration)
                    && seen.insert(f.name.clone())
                {
                    names.push(f.name.clone());
                }
            }
            zil_syntax::ast::ItemKind::Extern { function, .. } => {
                if has_test_attr(&item.attributes) {
                    signature_errors.push(Diagnostic::error(
                        Phase::Driver,
                        "E-TEST-SIGNATURE",
                        Some(function.span),
                        format!(
                            "`#[test]` cannot be applied to extern function `{}`",
                            function.name
                        ),
                    ));
                }
            }
            zil_syntax::ast::ItemKind::Aggregate(a) => {
                for method in &a.methods {
                    if has_test_attr(&method.attributes) {
                        signature_errors.push(Diagnostic::error(
                            Phase::Driver,
                            "E-TEST-SIGNATURE",
                            Some(method.span),
                            "`#[test]` is only supported on top-level functions",
                        ));
                    }
                }
            }
            zil_syntax::ast::ItemKind::Impl(imp) => {
                for member in &imp.members {
                    if has_test_attr(&member.attributes) {
                        signature_errors.push(Diagnostic::error(
                            Phase::Driver,
                            "E-TEST-SIGNATURE",
                            Some(member.span),
                            "`#[test]` is only supported on top-level functions",
                        ));
                    }
                }
            }
            zil_syntax::ast::ItemKind::Trait(tr) => {
                for member in &tr.members {
                    if has_test_attr(&member.attributes) {
                        signature_errors.push(Diagnostic::error(
                            Phase::Driver,
                            "E-TEST-SIGNATURE",
                            Some(member.span),
                            "`#[test]` is only supported on top-level functions",
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    if !signature_errors.is_empty() {
        let mut report = CompileReport::new(&source);
        report.phase = Phase::Driver;
        report.status = highest_category(&signature_errors);
        report.diagnostics = signature_errors;
        report.attach_diagnostic_snapshots([(source.file_id, source.text.as_str())]);
        report.seconds = start.elapsed().as_secs_f64();
        return Err(report);
    }
    Ok(names)
}

/// Result of running parser-based `zil fix` migration on a single `.zil` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FixFileOutcome {
    pub path: PathBuf,
    pub changed: bool,
    pub output: String,
}

/// Migrates a single in-memory source unit using the parser-based AST migrator
/// (`zil_syntax::fix`, driven by `zil_syntax::syntax_table`).
pub fn fix_source(source: &SourceUnit, limits: &Limits) -> CompileResult<String> {
    zil_syntax::fix::migrate_15_to_20_with_limits(source, limits)
}

/// Explicitly migrates a ZIL 0.9 source unit into ZIL 0.10 surface syntax,
/// including rewriting 0.9 `Fn(...)` (shared) to 0.10 `Fn^(...)`.
pub fn fix_source_09(source: &SourceUnit, limits: &Limits) -> CompileResult<String> {
    zil_syntax::fix::migrate_from_zero_nine_with_limits(source, limits)
}

fn collect_zil_files(path: &Path, out: &mut Vec<PathBuf>) -> CompileResult<()> {
    if path.is_file() {
        out.push(path.to_path_buf());
        return Ok(());
    }
    if !path.is_dir() {
        return Err(vec![Diagnostic::error(
            Phase::Driver,
            "E-FIX-PATH",
            None,
            format!("path not found: {}", path.display()),
        )]);
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(path)
        .map_err(|error| {
            vec![Diagnostic::error(
                Phase::Driver,
                "E-FIX-IO",
                None,
                format!("cannot read directory {}: {error}", path.display()),
            )]
        })?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .collect();
    entries.sort();
    for entry in entries {
        if entry.is_dir() {
            collect_zil_files(&entry, out)?;
        } else if entry.extension().and_then(|ext| ext.to_str()) == Some("zil") {
            out.push(entry);
        }
    }
    Ok(())
}

fn fix_path_with(
    path: &Path,
    write: bool,
    limits: &Limits,
    migrator: fn(&SourceUnit, &Limits) -> CompileResult<String>,
) -> CompileResult<Vec<FixFileOutcome>> {
    let mut files = Vec::new();
    collect_zil_files(path, &mut files)?;
    let mut outcomes = Vec::with_capacity(files.len());
    for (idx, file) in files.into_iter().enumerate() {
        let source = read_source_unit(&file, FileId(idx as u32), ModuleId(idx as u32), limits)
            .map_err(|diag| vec![diag])?;
        let migrated = migrator(&source, limits)?;
        let changed = migrated != source.text;
        if write && changed {
            fs::write(&file, &migrated).map_err(|error| {
                vec![Diagnostic::error(
                    Phase::Driver,
                    "E-FIX-WRITE",
                    None,
                    format!("cannot write {}: {error}", file.display()),
                )]
            })?;
        }
        outcomes.push(FixFileOutcome {
            path: file,
            changed,
            output: migrated,
        });
    }
    Ok(outcomes)
}

/// Runs parser-based `zil fix` across a file or directory of `.zil` files.
/// When `write` is true, modified files are updated in place.
pub fn fix_path(path: &Path, write: bool, limits: &Limits) -> CompileResult<Vec<FixFileOutcome>> {
    fix_path_with(path, write, limits, fix_source)
}

/// Runs explicit ZIL 0.9 -> 0.10 migration across a file or directory of `.zil` files.
pub fn fix_path_09(
    path: &Path,
    write: bool,
    limits: &Limits,
) -> CompileResult<Vec<FixFileOutcome>> {
    fix_path_with(path, write, limits, fix_source_09)
}

#[cfg(test)]
mod observed_graph_incremental_tests {
    use super::*;
    use zil_db::Dimension;

    fn assert_graphs_identical(
        label: &str,
        inc: &zil_db::ObservedGraph<Fingerprint>,
        full: &zil_db::ObservedGraph<Fingerprint>,
    ) {
        assert_eq!(
            inc.current_revision(),
            full.current_revision(),
            "{label}: revision mismatch"
        );
        assert_eq!(
            inc.bound_snapshot(),
            full.bound_snapshot(),
            "{label}: bound_snapshot mismatch"
        );
        assert_eq!(
            inc.is_available(),
            full.is_available(),
            "{label}: availability mismatch"
        );
        let inc_entries: BTreeMap<_, _> = inc.entries().collect();
        let full_entries: BTreeMap<_, _> = full.entries().collect();
        assert_eq!(
            inc_entries.len(),
            full_entries.len(),
            "{label}: entry count mismatch"
        );
        for (k, full_e) in &full_entries {
            let inc_e = inc_entries
                .get(k)
                .unwrap_or_else(|| panic!("{label}: missing node {k:?} in incremental graph"));
            assert_eq!(inc_e, full_e, "{label}: NodeEntry mismatch for {k:?}");
            for dim in [
                Dimension::NameVisibility,
                Dimension::Signature,
                Dimension::Effects,
                Dimension::Implementation,
                Dimension::LayoutAbi,
                Dimension::SourcePositions,
                Dimension::BuildInputs,
            ] {
                assert_eq!(
                    inc.consumers_of(k, dim),
                    full.consumers_of(k, dim),
                    "{label}: reverse_index mismatch for ({k:?}, {dim:?})"
                );
            }
        }
    }

    #[test]
    fn incremental_sync_matches_full_reference_across_lifecycle_transitions() {
        let mut session = CompilationSession::with_capacity(64);
        let mut ref_graph = zil_db::ObservedGraph::new();
        let mut ref_last: Option<(Fingerprint, Arc<zil_typeck::ObservedBaseline>)> = None;

        let opts_a = CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        };
        let mut opts_b = opts_a.clone();
        opts_b.limits.max_nodes = opts_a.limits.max_nodes.saturating_sub(1);

        let sync_ref = |session: &CompilationSession,
                        ref_graph: &mut zil_db::ObservedGraph<Fingerprint>,
                        ref_last: &mut Option<(Fingerprint, Arc<zil_typeck::ObservedBaseline>)>,
                        label: &str| {
            let snap = session
                .observed_graph()
                .bound_snapshot()
                .expect("expected available bound snapshot");
            let (scope, curr) = session
                .last_published_baseline
                .as_ref()
                .expect("expected published baseline")
                .clone();
            let prev = if ref_graph.is_available() {
                ref_last
                    .as_ref()
                    .filter(|(sk, _)| *sk == scope)
                    .map(|(_, b)| Arc::clone(b))
            } else {
                None
            };
            sync_observed_graph_full_reference(ref_graph, scope, snap, prev.as_deref(), &curr);
            *ref_last = Some((scope, curr));
            assert_graphs_identical(label, session.observed_graph(), ref_graph);
        };

        let src_a = r#"
fn helper_a(x: i32) -> i32 { return x + 1; }
fn helper_b(x: i32) -> i32 { return x + 2; }
fn caller(x: i32) -> i32 { return helper_a(x); }
fn main() -> i32 { return caller(10); }
"#;
        let src_b = r#"
fn helper_a(x: i32) -> i32 { return x + 10; }
fn helper_b(x: i32) -> i32 { return x + 2; }
fn caller(x: i32) -> i32 { return helper_b(x); }
fn main() -> i32 { return caller(10); }
"#;
        let src_del = r#"
fn helper_a(x: i32) -> i32 { return x + 1; }
fn caller(x: i32) -> i32 { return helper_a(x); }
fn main() -> i32 { return caller(10); }
"#;
        let src_inline = r#"
#[inline]
fn helper_a(x: i32) -> i32 { return x + 1; }
fn helper_b(x: i32) -> i32 { return x + 2; }
fn caller(x: i32) -> i32 { return helper_a(x); }
fn main() -> i32 { return caller(10); }
"#;

        let compile = |sess: &mut CompilationSession, text: &str, opts: &CompileOptions| {
            let unit = SourceUnit::new(FileId(0), ModuleId(0), "main.zil", text.to_owned());
            sess.compile_source_with_observer(&unit, opts, &mut |_| {})
        };

        // 1. Initial A
        let r = compile(&mut session, src_a, &opts_a);
        assert_eq!(
            (r.status, r.verification_runs),
            (ResultCategory::Success, 1)
        );
        sync_ref(&session, &mut ref_graph, &mut ref_last, "step1_A");

        // 2. B (body change + edge change in caller from helper_a -> helper_b while caller sig/effects unchanged)
        let r = compile(&mut session, src_b, &opts_a);
        assert_eq!(
            (r.status, r.verification_runs),
            (ResultCategory::Success, 1)
        );
        sync_ref(
            &session,
            &mut ref_graph,
            &mut ref_last,
            "step2_B_edge_change",
        );

        // 3. A -> B -> A (exact snapshot cache hit returning to A must advance changed_at!)
        let r = compile(&mut session, src_a, &opts_a);
        assert_eq!(
            (r.status, r.verification_runs),
            (ResultCategory::Success, 1)
        );
        sync_ref(&session, &mut ref_graph, &mut ref_last, "step3_A_return");

        // 4. Delete helper_b (tombstone) then recreate helper_b
        let r = compile(&mut session, src_del, &opts_a);
        assert_eq!(
            (r.status, r.verification_runs),
            (ResultCategory::Success, 1)
        );
        sync_ref(&session, &mut ref_graph, &mut ref_last, "step4_delete");

        let r = compile(&mut session, src_a, &opts_a);
        assert_eq!(
            (r.status, r.verification_runs),
            (ResultCategory::Success, 1)
        );
        sync_ref(&session, &mut ref_graph, &mut ref_last, "step5_recreate");

        // 5. Toggle #[inline] on helper_a (adds Implementation edge on caller)
        let r = compile(&mut session, src_inline, &opts_a);
        assert_eq!(
            (r.status, r.verification_runs),
            (ResultCategory::Success, 1)
        );
        sync_ref(
            &session,
            &mut ref_graph,
            &mut ref_last,
            "step6_inline_toggle",
        );

        // 6. Scope switch (different limits)
        let r = compile(&mut session, src_a, &opts_b);
        assert_eq!(
            (r.status, r.verification_runs),
            (ResultCategory::Success, 1)
        );
        sync_ref(
            &session,
            &mut ref_graph,
            &mut ref_last,
            "step7_scope_switch",
        );

        // 7a. Early cancellation before parsing preserves the previous valid graph.
        let opts_early_cancel = CompileOptions {
            cancellation: CancellationToken::new(),
            ..opts_a.clone()
        };
        opts_early_cancel.cancellation.cancel();
        let r_early = compile(&mut session, src_b, &opts_early_cancel);
        assert_eq!(r_early.status, ResultCategory::Cancelled);
        assert_graphs_identical("step8a_early_cancel", session.observed_graph(), &ref_graph);

        // 7b. Mid-verify cancellation marks the graph unavailable, then subsequent compile recovers cleanly.
        let opts_mid_cancel = CompileOptions {
            stop_after: Stage::Verify,
            cancellation: CancellationToken::new(),
            ..CompileOptions::default()
        };
        let cancel_tok = opts_mid_cancel.cancellation.clone();
        let unit_b = SourceUnit::new(FileId(0), ModuleId(0), "main.zil", src_b.to_owned());
        let r_cancel = session.compile_source_with_observer(&unit_b, &opts_mid_cancel, &mut |ev| {
            if ev.phase == Phase::Verify {
                cancel_tok.cancel();
            }
        });
        assert_eq!(r_cancel.status, ResultCategory::Cancelled);
        assert!(!session.observed_graph().is_available());
        ref_graph.advance_revision();
        ref_graph.mark_unavailable();
        ref_last = None;
        assert_graphs_identical("step8b_mid_cancel", session.observed_graph(), &ref_graph);

        let r = compile(&mut session, src_a, &opts_a);
        assert_eq!(
            (r.status, r.verification_runs),
            (ResultCategory::Success, 1)
        );
        sync_ref(&session, &mut ref_graph, &mut ref_last, "step9_recovered");

        // 8. Long 130-step sequence crossing 63/64/65 and 127/128/129 with active graph reads
        for i in 1..=130 {
            let src = format!(
                "fn helper_a(x: i32) -> i32 {{ return x + {i}; }}\n\
                 fn helper_b(x: i32) -> i32 {{ return x + 2; }}\n\
                 fn caller(x: i32) -> i32 {{ return helper_a(x); }}\n\
                 fn main() -> i32 {{ return caller(10); }}\n"
            );
            let r = compile(&mut session, &src, &opts_a);
            assert_eq!(
                (r.status, r.verification_runs),
                (ResultCategory::Success, 1)
            );
            sync_ref(
                &session,
                &mut ref_graph,
                &mut ref_last,
                &format!("long_step_{i}"),
            );
        }
    }
}
