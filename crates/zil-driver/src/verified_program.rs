//! Shared Layer-1 verified program snapshot for `check`, `build`, and `prove`.
//!
//! `VerifiedProgram` can only be constructed inside `zil-driver` from a real
//! `zil_check::VerifiedModule` returned by `zil_check::check_module` or
//! `zil_check::check_module_shared` after all applicable CT, source-fidelity,
//! and deployment policy checks have passed.
//! External callers cannot manufacture a `VerifiedProgram` from raw bytes,
//! diagnostics, or cached query metadata.

use std::path::PathBuf;
use std::sync::Arc;

use zil_base::{
    AsyncCapacityReport, AsyncDeploymentPolicy, FileId, Fingerprint, FingerprintBuilder, Limits,
    ModuleId, NoHeapAsyncStoragePlan, TargetProfile,
};
use zil_check::VerifiedModule;
use zil_ir::body::{Module, SourceMap};

use crate::{CompileOptions, CompileReport, SyntaxLock};

/// A single frozen source module captured during a compilation request.
#[derive(Clone, Debug)]
pub struct SourceModuleSnapshot {
    pub logical_path: String,
    pub fs_path: Option<PathBuf>,
    pub file_id: FileId,
    pub module_id: ModuleId,
    pub fingerprint: Fingerprint,
    pub text: String,
    pub ast: zil_syntax::ast::Module,
}

/// Immutable, request-scoped source snapshot frozen at frontend entry.
///
/// Retained on demand (`retain_sources = true`) for consumers such as Layer-2
/// formal verification (`prove`) that require exact unstripped source/AST
/// provenance bound to the same module version as `VerifiedModule`. Ordinary
/// `check`/`build` requests release raw source texts and ASTs once CT and
/// source-fidelity checks complete.
#[derive(Clone, Debug)]
pub struct SourceSnapshot {
    modules: Vec<SourceModuleSnapshot>,
    entry_fingerprint: Fingerprint,
    input_fingerprint: Fingerprint,
}

impl SourceSnapshot {
    pub(crate) fn new(modules: Vec<SourceModuleSnapshot>, entry_fingerprint: Fingerprint) -> Self {
        let mut h = FingerprintBuilder::new();
        h.update(b"zil-source-snapshot-v1\0");
        h.update(&(modules.len() as u64).to_le_bytes());
        for m in &modules {
            h.update(&m.file_id.0.to_le_bytes());
            h.update(&m.module_id.0.to_le_bytes());
            h.update(m.logical_path.as_bytes());
            h.update(b"\0");
            h.update(&m.fingerprint.0);
        }
        let input_fingerprint = h.digest();
        Self {
            modules,
            entry_fingerprint,
            input_fingerprint,
        }
    }

    pub fn modules(&self) -> &[SourceModuleSnapshot] {
        &self.modules
    }

    pub fn entry(&self) -> Option<&SourceModuleSnapshot> {
        self.modules.first()
    }

    /// Entry module source fingerprint matching `CompileReport::input_fingerprint`.
    pub fn entry_fingerprint(&self) -> Fingerprint {
        self.entry_fingerprint
    }

    /// Whole-snapshot fingerprint covering every frozen module in the import graph.
    pub fn input_fingerprint(&self) -> Fingerprint {
        self.input_fingerprint
    }
}

/// Frozen compilation context that governed verification of a [`VerifiedProgram`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextKey {
    pub target: TargetProfile,
    pub limits: Limits,
    pub async_policy: AsyncDeploymentPolicy,
    pub build_inputs: Fingerprint,
    pub syntax_lock: Option<SyntaxLock>,
}

impl ContextKey {
    pub(crate) fn from_options(options: &CompileOptions) -> Self {
        Self {
            target: options.target.clone(),
            limits: options.limits.clone(),
            async_policy: options.async_policy.clone(),
            build_inputs: options.build_inputs,
            syntax_lock: options.syntax_lock.clone(),
        }
    }
}

/// Outcome of deployment-specific static checks (`spec/async.md §10.3–§10.4` & Wasm32 freestanding).
#[derive(Clone, Debug, Default)]
pub struct DeploymentResult {
    pub no_heap_async_storage: Option<NoHeapAsyncStoragePlan>,
    pub capacity_report: Option<AsyncCapacityReport>,
    pub(crate) wasm_entry: Option<zil_backend_llvm::WasmEntryBuildSpec>,
}

impl DeploymentResult {
    /// Sealed Wasm32 entry deployment specification bound to the owning [`VerifiedProgram`].
    pub fn wasm_entry(&self) -> Option<&zil_backend_llvm::WasmEntryBuildSpec> {
        self.wasm_entry.as_ref()
    }
}

/// Private-constructed, read-only verified program ready for downstream
/// consumers (`check`, `build_verified`, or `prove_verified`) within a single
/// compilation request.
#[derive(Debug)]
pub struct VerifiedProgram {
    checked: VerifiedModule,
    entries: zil_check::VerifiedEntryTable,
    sources: Option<SourceSnapshot>,
    source_map: Option<Arc<SourceMap>>,
    context: ContextKey,
    deployment: DeploymentResult,
    snapshot_key: Fingerprint,
}

impl VerifiedProgram {
    pub(crate) fn new(
        checked: VerifiedModule,
        entries: zil_check::VerifiedEntryTable,
        sources: Option<SourceSnapshot>,
        source_map: Option<Arc<SourceMap>>,
        context: ContextKey,
        deployment: DeploymentResult,
        snapshot_key: Fingerprint,
    ) -> Self {
        assert!(
            entries.belongs_to(&checked),
            "VerifiedEntryTable must share the exact VerifiedModule snapshot seal"
        );
        if let Some(ref wasm_entry) = deployment.wasm_entry {
            assert!(
                wasm_entry.belongs_to(&checked),
                "DeploymentResult wasm_entry must share the exact VerifiedModule snapshot seal"
            );
        }
        Self {
            checked,
            entries,
            sources,
            source_map,
            context,
            deployment,
            snapshot_key,
        }
    }

    /// Identity of the verified input snapshot (`program_semantic_key`) used to bind
    /// this verified program to [`crate::CompilationSession::observed_graph`].
    pub fn snapshot_key(&self) -> Fingerprint {
        self.snapshot_key
    }

    /// The underlying independently verified module capability from `zil-check`.
    pub fn verified_module(&self) -> &VerifiedModule {
        &self.checked
    }

    /// Sealed AST-reconciled entry-point table produced by independent fidelity checking.
    pub fn entries(&self) -> &zil_check::VerifiedEntryTable {
        &self.entries
    }

    /// Authoritative read-only Body IR module.
    pub fn module(&self) -> &Module {
        self.checked.module()
    }

    /// Frozen request sources, present when requested with `retain_sources = true`.
    pub fn sources(&self) -> Option<&SourceSnapshot> {
        self.sources.as_ref()
    }

    /// Body-IR-to-source mapping, present when requested with `retain_sources = true`.
    pub fn source_map(&self) -> Option<&SourceMap> {
        self.source_map.as_deref()
    }

    /// Frozen compilation context key.
    pub fn context(&self) -> &ContextKey {
        &self.context
    }

    /// Static deployment check outcome from initial verification.
    /// Note: `build_verified` always re-runs deployment checks for the active `options.entry`.
    pub fn deployment(&self) -> &DeploymentResult {
        &self.deployment
    }
}

/// Result of running the shared Layer-1 frontend (`CompilationSession::prepare_verified`).
#[derive(Debug)]
pub enum FrontendResult {
    /// Request terminated before producing a verified program (error,
    /// cancellation, unsupported profile, deployment rejection, or explicit
    /// early stop `stop_after <= Stage::Analyze`).
    Stopped(CompileReport),
    /// Layer-1 verification and deployment policy checks succeeded.
    Ready {
        program: Box<VerifiedProgram>,
        report: CompileReport,
    },
}
