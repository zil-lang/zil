//! Layer-2 Formal Verification Driver (`zil prove`).
//!
//! Built directly on top of the shared Layer-1 [`VerifiedProgram`] snapshot:
//! - Ordinary compilation (`zil check`, `zil build`, `zil run`, `zil test`) NEVER
//!   reads `.zilp` sidecars and NEVER invokes `zil-prove`.
//! - `prove_path` / `prove_source` obtain a genuine [`VerifiedProgram`] through
//!   [`CompilationSession::prepare_verified`] (`retain_sources = true`) with zero
//!   duplicated frontend or checker passes.
//! - `prove_verified` / `prove_verified_with_cache` consume an already-prepared
//!   [`VerifiedProgram`], load per-module sibling `.zilp` sidecars, enforce
//!   per-module orphan and sidecar rules, bind target `pointer_width`, and pass
//!   strictly grouped per-module inputs to `zil_prove::prove_program_with_cache`
//!   without ever flattening ASTs or source text across modules.
//! - Optional cross-process `--proof-cache <DIR>` persists ONLY independently
//!   replayable artifacts (`AletheProof` and `LeanExternal`) via `zil_db::ArtifactCache`
//!   and `zil_prove::{encode_replayable_artifact, decode_replayable_artifact}`,
//!   unconditionally refusing `SmtTrusted` and serialized `SAT(H)` on disk.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;
use zil_base::{
    Diagnostic, FileId, Fingerprint, FingerprintBuilder, ModuleId, Phase, ResultCategory,
    SourceUnit,
};
use zil_db::{
    ArtifactCache, CacheRead, ComputedNode, DefKey, Dimension, EdgeRecorder, NodeKey,
    ObservedGraph, QueryKind, tombstone_fingerprint,
};
use zil_prove::{
    CachedProofArtifact, LeanProofReceipt, ObservedProofGoal, ProofCacheKey, ProofOrigin,
    ProofReuseCache, ProveModuleInput, ProveOptions, ProvedModule, SessionProofCache,
    VacuityStatus, decode_replayable_artifact, encode_replayable_artifact, live_lean_version,
    prove_program_with_cache, status_is_unbounded_proved,
};
use zil_syntax::ast::FormalItem;
use zil_syntax::formal::parse_zilp_source;

use crate::input_view::{FsInputView, InputError, InputView};
use crate::{CompilationSession, CompileOptions, FrontendResult, Stage, VerifiedProgram};

const ALLOWED_LEAN_AXIOMS: &[&str] = &["propext", "Classical.choice", "Quot.sound"];

#[derive(Clone, Debug, Default)]
pub struct ProveCliOptions {
    pub prove: ProveOptions,
    pub compile: CompileOptions,
    /// Optional on-disk cross-process cache directory for independently replayable
    /// proof artifacts (`AletheProof`; never `SmtTrusted`, never `SAT(H)`, and disk
    /// `LeanExternal` entries are integrity-checked hints only that ALWAYS trigger live
    /// `lean` re-verification before granting `ProvedLeanExternal`).
    pub proof_cache_dir: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct ProveReport {
    pub proved: Option<ProvedModule>,
    pub diagnostics: Vec<Diagnostic>,
    pub phase: Phase,
    pub status: ResultCategory,
    pub seconds: f64,
    pub sidecar_files: Vec<PathBuf>,
    /// Canonical `.zil` and `.zilp` paths observed during this prove request (`Some(fp)` when
    /// present, `None` when probed and absent), enabling late-reply staleness validation in LSP.
    pub observed_inputs: BTreeMap<PathBuf, Option<Fingerprint>>,
    /// Number of Layer-1 `zil_check::check_module` runs performed when preparing the input.
    pub verification_runs: usize,
    /// Real Layer-2 prover invocations observed during this prove request.
    pub prover_calls: usize,
    /// Real external SMT/Lean subprocess launches observed during this prove request.
    pub external_solver_invocations: usize,
}

impl ProveReport {
    pub fn verdict(&self) -> Option<zil_prove::ProveVerdict> {
        if let Some(p) = &self.proved {
            Some(p.verdict())
        } else if self.status == ResultCategory::Cancelled {
            Some(zil_prove::ProveVerdict::Cancelled)
        } else {
            None
        }
    }

    pub fn policy_verdict(&self) -> Option<zil_prove::ProveVerdict> {
        if let Some(p) = &self.proved {
            Some(p.policy_verdict())
        } else if self.status == ResultCategory::Cancelled {
            Some(zil_prove::ProveVerdict::Cancelled)
        } else {
            None
        }
    }

    pub fn is_proved(&self) -> bool {
        self.status == ResultCategory::Success
            && self.proved.as_ref().is_some_and(ProvedModule::is_proved)
    }
}

/// Fail-closed disk-backed proof cache adapter layering optional same-process
/// [`SessionProofCache`] over a cross-process [`ArtifactCache`].
///
/// Trust boundaries:
/// - Disk VC entries ALWAYS decode through [`decode_replayable_artifact`] (which
///   unconditionally rejects `SmtTrusted`, bad magic, version mismatches, and
///   corrupted SHA-256 checksums) and ALWAYS return `in_memory_trusted = false`,
///   forcing live `SAT(H)` anti-vacuity checks and full semantic Alethe
///   re-verification against the live VC.
/// - Disk `LeanExternal` entries are NEVER trusted on their serialized `exit_code`,
///   `used_axioms`, or `executed_lean_binary` flags across processes: corrupt/forged
///   blobs are evicted and counted in `take_corrupt_lean_rejections`, while well-formed
///   disk entries act strictly as non-authoritative hints returning `None` so live
///   `lean` execution ALWAYS re-verifies the theorem fresh before granting
///   `ProvedLeanExternal`! (Same-process `SessionProofCache` hits remain trusted
///   because this process itself executed `lean`.)
/// - `SAT(H)` premise entries are NEVER read from or written to disk.
/// - Corrupted disk blobs are evicted immediately and counted in
///   `take_corrupt_vc_rejections` / `take_corrupt_lean_rejections`.
pub(crate) struct DiskProofReuseCache {
    session: Option<Arc<SessionProofCache>>,
    disk: ArtifactCache,
    corrupt_vc_rejections: AtomicUsize,
    corrupt_lean_rejections: AtomicUsize,
}

impl DiskProofReuseCache {
    pub(crate) fn new(session: Option<Arc<SessionProofCache>>, root: impl Into<PathBuf>) -> Self {
        Self {
            session,
            disk: ArtifactCache::new(root),
            corrupt_vc_rejections: AtomicUsize::new(0),
            corrupt_lean_rejections: AtomicUsize::new(0),
        }
    }

    fn disk_vc_key(key: ProofCacheKey) -> Fingerprint {
        let mut b = FingerprintBuilder::new();
        b.update(b"zil.prove.disk.vc.v1\0");
        b.update(&key.0.0);
        b.digest()
    }

    pub(crate) fn disk_lean_key(key: Fingerprint) -> Fingerprint {
        let mut b = FingerprintBuilder::new();
        b.update(b"zil.prove.disk.lean.v1\0");
        b.update(&key.0);
        b.digest()
    }
}

impl ProofReuseCache for DiskProofReuseCache {
    fn is_in_memory_trusted(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.is_in_memory_trusted())
    }

    fn get_vc(&self, key: ProofCacheKey) -> Option<(CachedProofArtifact, bool)> {
        if let Some(sess) = &self.session
            && let Some(hit) = sess.get_vc(key)
        {
            return Some(hit);
        }
        let dk = Self::disk_vc_key(key);
        match self.disk.inspect_candidate(dk) {
            Ok(CacheRead::Candidate(bytes)) => match decode_replayable_artifact(&bytes) {
                Ok(art @ CachedProofArtifact::AletheProof { .. }) => Some((art, false)),
                Ok(_) | Err(_) => {
                    let _ = self.disk.remove_candidate(dk);
                    self.corrupt_vc_rejections.fetch_add(1, Ordering::Relaxed);
                    None
                }
            },
            Ok(CacheRead::Corrupt(_)) => {
                let _ = self.disk.remove_candidate(dk);
                self.corrupt_vc_rejections.fetch_add(1, Ordering::Relaxed);
                None
            }
            Ok(CacheRead::Missing) | Err(_) => None,
        }
    }

    fn put_vc(&self, key: ProofCacheKey, artifact: CachedProofArtifact) {
        if let Some(sess) = &self.session {
            sess.put_vc(key, artifact.clone());
        }
        // Only independently replayable artifacts (`AletheProof`) serialize;
        // `SmtTrusted` is unconditionally rejected by `encode_replayable_artifact`.
        if artifact.is_disk_replayable_without_live_recheck()
            && let Ok(bytes) = encode_replayable_artifact(&artifact)
        {
            let _ = self.disk.write_candidate(Self::disk_vc_key(key), &bytes);
        }
    }

    fn evict_vc(&self, key: ProofCacheKey) {
        if let Some(sess) = &self.session {
            sess.evict_vc(key);
        }
        let _ = self.disk.remove_candidate(Self::disk_vc_key(key));
    }

    fn get_premise_sat(&self, premise_key: Fingerprint) -> Option<VacuityStatus> {
        // NEVER consult disk for `SAT(H)` premises; same-process session only.
        self.session
            .as_ref()
            .and_then(|s| s.get_premise_sat(premise_key))
    }

    fn put_premise_sat(&self, premise_key: Fingerprint, status: VacuityStatus) {
        if let Some(sess) = &self.session {
            sess.put_premise_sat(premise_key, status);
        }
    }

    fn get_lean(&self, key: Fingerprint) -> Option<LeanProofReceipt> {
        self.get_lean_for_version(key, live_lean_version())
    }

    fn put_lean(&self, key: Fingerprint, receipt: LeanProofReceipt) {
        self.put_lean_for_version(key, receipt, live_lean_version());
    }

    fn evict_lean(&self, key: Fingerprint) {
        if let Some(sess) = &self.session {
            sess.evict_lean(key);
        }
        let _ = self.disk.remove_candidate(Self::disk_lean_key(key));
    }

    fn get_lean_for_version(
        &self,
        key: Fingerprint,
        lean_version: &str,
    ) -> Option<LeanProofReceipt> {
        // Same-process trusted in-memory session cache may replay receipts produced by
        // this process's own live `lean` execution.
        if let Some(sess) = &self.session
            && let Some(rec) = sess.get_lean_for_version(key, lean_version)
        {
            return Some(rec);
        }
        // Cross-process disk Lean entries MUST NEVER be trusted on their serialized
        // `exit_code` / `used_axioms` / digest fields alone! Validate wire integrity so
        // tampered/corrupt/forged entries are evicted and accounted in `lean_replay_rejections`,
        // and ALWAYS return `None` so `run_lean_verifier_with_bin_and_cache` executes the real
        // `lean` binary fresh before granting `ProvedLeanExternal`.
        let dk = Self::disk_lean_key(key);
        match self.disk.inspect_candidate(dk) {
            Ok(CacheRead::Candidate(bytes)) => match decode_replayable_artifact(&bytes) {
                Ok(CachedProofArtifact::LeanExternal {
                    receipt,
                    lean_version: cached_ver,
                }) => {
                    let axioms_ok = receipt
                        .used_axioms
                        .iter()
                        .all(|ax| ALLOWED_LEAN_AXIOMS.contains(&ax.as_str()));
                    if cached_ver != lean_version
                        || receipt.exit_code != 0
                        || !receipt.executed_lean_binary
                        || !axioms_ok
                    {
                        let _ = self.disk.remove_candidate(dk);
                        self.corrupt_lean_rejections.fetch_add(1, Ordering::Relaxed);
                    }
                    // Even for a well-formed disk hint, NEVER grant `ProvedLeanExternal`
                    // across processes without fresh live `lean` re-verification.
                    None
                }
                Ok(_) | Err(_) => {
                    let _ = self.disk.remove_candidate(dk);
                    self.corrupt_lean_rejections.fetch_add(1, Ordering::Relaxed);
                    None
                }
            },
            Ok(CacheRead::Corrupt(_)) => {
                let _ = self.disk.remove_candidate(dk);
                self.corrupt_lean_rejections.fetch_add(1, Ordering::Relaxed);
                None
            }
            Ok(CacheRead::Missing) | Err(_) => None,
        }
    }

    fn put_lean_for_version(
        &self,
        key: Fingerprint,
        receipt: LeanProofReceipt,
        lean_version: &str,
    ) {
        if let Some(sess) = &self.session {
            sess.put_lean_for_version(key, receipt.clone(), lean_version);
        }
        let artifact = CachedProofArtifact::LeanExternal {
            receipt,
            lean_version: lean_version.to_owned(),
        };
        if let Ok(bytes) = encode_replayable_artifact(&artifact) {
            let _ = self.disk.write_candidate(Self::disk_lean_key(key), &bytes);
        }
    }

    fn take_corrupt_vc_rejections(&self) -> usize {
        let local = self.corrupt_vc_rejections.swap(0, Ordering::Relaxed);
        let sess = self
            .session
            .as_ref()
            .map_or(0, |s| s.take_corrupt_vc_rejections());
        local + sess
    }

    fn take_corrupt_lean_rejections(&self) -> usize {
        let local = self.corrupt_lean_rejections.swap(0, Ordering::Relaxed);
        let sess = self
            .session
            .as_ref()
            .map_or(0, |s| s.take_corrupt_lean_rejections());
        local + sess
    }

    fn get_module_goals(&self, module_name: &str) -> Option<Vec<ObservedProofGoal>> {
        self.session
            .as_ref()
            .and_then(|s| s.get_module_goals(module_name))
    }

    fn put_module_goals(&self, module_name: &str, goals: Vec<ObservedProofGoal>) {
        if let Some(sess) = &self.session {
            sess.put_module_goals(module_name, goals);
        }
    }
}

/// Runs the unified Layer-1 + Layer-2 formal verification pipeline exclusively through
/// `input: &dyn InputView` (reading `.zil` entry/imports AND `.zilp` sidecars — including
/// unsaved editor overlays and masked/deleted sidecars — from the same immutable snapshot)
/// with cooperative cancellation.
pub fn prove_input_view(
    entry_path: &Path,
    input: &dyn InputView,
    opts: &ProveOptions,
    reuse_cache: Option<&dyn ProofReuseCache>,
) -> Result<ProvedModule, ProveReport> {
    let cli_opts = ProveCliOptions {
        prove: opts.clone(),
        compile: CompileOptions::default(),
        proof_cache_dir: None,
    };
    let report = prove_input_view_report(entry_path, input, &cli_opts, reuse_cache);
    if let Some(proved) = report.proved {
        Ok(proved)
    } else {
        Err(report)
    }
}

/// Full-report variant of [`prove_input_view`] carrying diagnostics, telemetry, sidecar paths,
/// and exact `observed_inputs` fingerprints for CLI and LSP callers.
pub fn prove_input_view_report(
    entry_path: &Path,
    input: &dyn InputView,
    options: &ProveCliOptions,
    reuse_cache: Option<&dyn ProofReuseCache>,
) -> ProveReport {
    let telemetry = zil_base::telemetry::InvocationScope::begin();
    let start = Instant::now();
    let mut compile_opts = options.compile.clone();
    compile_opts.stop_after = Stage::Verify;
    let mut prove_opts = options.prove.clone();
    // Unify cooperative cancellation token across Layer-1 and Layer-2.
    if let Some(tok) = &prove_opts.cancellation {
        compile_opts.cancellation = tok.clone();
    } else {
        prove_opts.cancellation = Some(compile_opts.cancellation.clone());
    }

    let mod_name = entry_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("main")
        .to_owned();
    let mut session = CompilationSession::new();
    let mut res = match session.prepare_verified_input_view(entry_path, input, &compile_opts, true)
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
            let disk_cache = if reuse_cache.is_none() {
                options
                    .proof_cache_dir
                    .as_ref()
                    .map(|dir| DiskProofReuseCache::new(None, dir))
            } else {
                None
            };
            let cache_ref: Option<&dyn ProofReuseCache> =
                reuse_cache.or_else(|| disk_cache.as_ref().map(|c| c as &dyn ProofReuseCache));
            let mut res = prove_verified_with_cache_and_input(
                &mod_name,
                &program,
                None,
                &prove_opts,
                cache_ref,
                input,
                compile_opts.limits.max_source_bytes,
            );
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

/// Runs Layer-1 safety verification (via the shared [`CompilationSession`] frontend)
/// followed by Layer-2 formal verification (`zil prove`) on a filesystem `.zil`
/// entrypoint, delegating directly to [`prove_input_view_report`] with [`FsInputView`]
/// so CLI and Editor execute the exact same single pipeline.
pub fn prove_path(path: &Path, options: &ProveCliOptions) -> ProveReport {
    prove_input_view_report(path, &FsInputView, options, None)
}

/// Runs Layer-1 safety verification followed by Layer-2 formal verification on an
/// in-memory `.zil` source string plus optional inline `.zilp` sidecar text.
pub fn prove_source(
    module_name: &str,
    source_text: &str,
    sidecar_text: Option<&str>,
    options: &ProveCliOptions,
) -> ProveReport {
    let telemetry = zil_base::telemetry::InvocationScope::begin();
    let start = Instant::now();
    let mut compile_opts = options.compile.clone();
    compile_opts.stop_after = Stage::Verify;
    let mut prove_opts = options.prove.clone();
    if let Some(tok) = &prove_opts.cancellation {
        compile_opts.cancellation = tok.clone();
    } else {
        prove_opts.cancellation = Some(compile_opts.cancellation.clone());
    }
    let unit = SourceUnit::new(
        FileId(0),
        ModuleId(0),
        format!("{module_name}.zil"),
        source_text.to_owned(),
    );
    let mut session = CompilationSession::new();
    let mut res = match session.prepare_verified_source_with_observer(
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
            let disk_cache = options
                .proof_cache_dir
                .as_ref()
                .map(|dir| DiskProofReuseCache::new(None, dir));
            let cache_ref: Option<&dyn ProofReuseCache> =
                disk_cache.as_ref().map(|c| c as &dyn ProofReuseCache);
            let mut res = prove_verified_with_cache_and_input(
                module_name,
                &program,
                sidecar_text,
                &prove_opts,
                cache_ref,
                &FsInputView,
                compile_opts.limits.max_source_bytes,
            );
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

/// Runs Layer-2 formal verification directly on an already-prepared Layer-1
/// [`VerifiedProgram`] (built with `retain_sources = true`), avoiding any duplicate
/// parse, typecheck, solve, or safety-check work.
pub fn prove_verified(
    module_name: &str,
    program: &VerifiedProgram,
    inline_sidecar: Option<&str>,
    options: &ProveOptions,
) -> ProveReport {
    prove_verified_with_cache(module_name, program, inline_sidecar, options, None)
}

/// Runs Layer-2 formal verification directly on an already-prepared Layer-1
/// [`VerifiedProgram`] with an optional [`ProofReuseCache`], automatically binding
/// target `pointer_width` from [`VerifiedProgram::context`].
pub fn prove_verified_with_cache(
    module_name: &str,
    program: &VerifiedProgram,
    inline_sidecar: Option<&str>,
    options: &ProveOptions,
    cache: Option<&dyn ProofReuseCache>,
) -> ProveReport {
    prove_verified_with_cache_and_input(
        module_name,
        program,
        inline_sidecar,
        options,
        cache,
        &FsInputView,
        CompileOptions::default().limits.max_source_bytes,
    )
}

/// Runs Layer-2 formal verification on an already-prepared [`VerifiedProgram`] while reading
/// all sibling `.zilp` sidecars exclusively through `input: &dyn InputView`.
pub(crate) fn prove_verified_with_cache_and_input(
    module_name: &str,
    program: &VerifiedProgram,
    inline_sidecar: Option<&str>,
    options: &ProveOptions,
    cache: Option<&dyn ProofReuseCache>,
    input: &dyn InputView,
    max_source_bytes: usize,
) -> ProveReport {
    let telemetry = zil_base::telemetry::InvocationScope::begin();
    let start = Instant::now();
    let Some(sources) = program.sources() else {
        let counts = telemetry.elapsed();
        return ProveReport {
            proved: None,
            diagnostics: vec![Diagnostic::error(
                Phase::Driver,
                "E-PROVE-NO-SOURCES",
                None,
                "prove_verified requires a VerifiedProgram prepared with retain_sources = true",
            )],
            phase: Phase::Driver,
            status: ResultCategory::SafeReject,
            seconds: start.elapsed().as_secs_f64(),
            sidecar_files: Vec::new(),
            observed_inputs: BTreeMap::new(),
            verification_runs: 0,
            prover_calls: counts.prover_calls,
            external_solver_invocations: counts.external_solver_invocations,
        };
    };

    let user_modules: Vec<_> = sources
        .modules()
        .iter()
        .filter(|m| m.logical_path.is_empty() || !m.logical_path.starts_with("std."))
        .collect();

    let mut sidecar_files: Vec<PathBuf> = Vec::new();
    let mut observed_inputs: BTreeMap<PathBuf, Option<Fingerprint>> = BTreeMap::new();
    let mut per_mod_sidecars: Vec<Vec<FormalItem>> = vec![Vec::new(); user_modules.len()];
    let mut sidecar_errors: Vec<Diagnostic> = Vec::new();

    for (idx, m) in user_modules.iter().enumerate() {
        let mod_label = if m.logical_path.is_empty() {
            module_name
        } else {
            m.logical_path.as_str()
        };

        if m.logical_path.is_empty()
            && let Some(text) = inline_sidecar
        {
            let sidecar_unit = SourceUnit::new(
                FileId(9_999),
                m.module_id,
                format!("{module_name}.zilp"),
                text.to_owned(),
            );
            match parse_zilp_source(&sidecar_unit) {
                Ok(items) => {
                    if let Err(errs) =
                        zil_prove::lower_spec_module_with_source(mod_label, &m.ast, &m.text, &items)
                    {
                        for e in errs {
                            sidecar_errors.push(Diagnostic::error(
                                Phase::Verify,
                                "E-PROVE-SIDECAR",
                                e.span,
                                e.message,
                            ));
                        }
                    } else {
                        per_mod_sidecars[idx].extend(items);
                    }
                }
                Err(diags) => sidecar_errors.extend(diags),
            }
        }

        if let Some(fs_path) = m.fs_path.as_deref() {
            let canon_mod = input.canonicalize(fs_path);
            observed_inputs.insert(canon_mod, Some(Fingerprint::of(m.text.as_bytes())));

            let sidecar_path = input.canonicalize(&fs_path.with_extension("zilp"));
            if input.file_state(&sidecar_path).exists() {
                match input.read_file(&sidecar_path, max_source_bytes) {
                    Ok(src) => {
                        observed_inputs.insert(sidecar_path.clone(), Some(src.fingerprint));
                        let sidecar_unit = SourceUnit::new(
                            FileId(10_000 + idx as u32),
                            m.module_id,
                            sidecar_path.display().to_string(),
                            src.text.as_ref().to_owned(),
                        );
                        match parse_zilp_source(&sidecar_unit) {
                            Ok(items) => {
                                if let Err(errs) = zil_prove::lower_spec_module_with_source(
                                    mod_label, &m.ast, &m.text, &items,
                                ) {
                                    for e in errs {
                                        sidecar_errors.push(Diagnostic::error(
                                            Phase::Verify,
                                            "E-PROVE-SIDECAR",
                                            e.span,
                                            format!("{}: {}", sidecar_path.display(), e.message),
                                        ));
                                    }
                                } else {
                                    sidecar_files.push(sidecar_path);
                                    per_mod_sidecars[idx].extend(items);
                                }
                            }
                            Err(diags) => sidecar_errors.extend(diags),
                        }
                    }
                    Err(InputError::NotFound) => {
                        observed_inputs.insert(sidecar_path, None);
                    }
                    Err(err) => {
                        observed_inputs.insert(sidecar_path.clone(), None);
                        sidecar_errors.push(err.into_diagnostic(&sidecar_path));
                    }
                }
            } else {
                observed_inputs.insert(sidecar_path, None);
            }
        }
    }

    if !sidecar_errors.is_empty() {
        let counts = telemetry.elapsed();
        return ProveReport {
            proved: None,
            phase: Phase::Verify,
            status: ResultCategory::SafeReject,
            diagnostics: sidecar_errors,
            seconds: start.elapsed().as_secs_f64(),
            sidecar_files,
            observed_inputs,
            verification_runs: 0,
            prover_calls: counts.prover_calls,
            external_solver_invocations: counts.external_solver_invocations,
        };
    }

    let prove_inputs: Vec<ProveModuleInput<'_>> = user_modules
        .iter()
        .enumerate()
        .map(|(idx, m)| ProveModuleInput {
            logical_path: m.logical_path.as_str(),
            ast: &m.ast,
            raw_source: m.text.as_str(),
            sidecar_items: &per_mod_sidecars[idx],
        })
        .collect();

    // Cross-target `prove` (e.g. wasm32-unknown-unknown) is explicitly Unsupported in v1.
    if program.context().target.triple != zil_base::TargetProfile::host_llvm().triple {
        let counts = telemetry.elapsed();
        return ProveReport {
            proved: None,
            phase: Phase::Verify,
            status: ResultCategory::Unsupported,
            diagnostics: vec![Diagnostic::new(
                Phase::Verify,
                ResultCategory::Unsupported,
                "E-PROVE-TARGET-UNSUPPORTED",
                format!(
                    "cross-target prove is unsupported for target '{}'",
                    program.context().target.triple
                ),
                None,
            )],
            seconds: start.elapsed().as_secs_f64(),
            sidecar_files,
            observed_inputs,
            verification_runs: 0,
            prover_calls: counts.prover_calls,
            external_solver_invocations: counts.external_solver_invocations,
        };
    }

    // Unconditionally bind `pointer_width` to Layer-1's frozen compilation target so
    // a 64-bit `VerifiedProgram` can never be proved under a narrower 32-bit override.
    let target_pw = u32::from(program.context().target.pointer_width);
    let mut effective_opts = options.clone();
    if target_pw != 0 {
        effective_opts.pointer_width = target_pw;
    }

    let proved = prove_program_with_cache(
        module_name,
        program.verified_module(),
        &prove_inputs,
        &effective_opts,
        cache,
    );
    let eff_verdict = if effective_opts.policy.is_some() {
        proved.policy_verdict()
    } else {
        proved.verdict()
    };
    let status = match eff_verdict {
        zil_prove::ProveVerdict::Proved
        | zil_prove::ProveVerdict::ProvedWithAssumptions
        | zil_prove::ProveVerdict::BoundedPass => ResultCategory::Success,
        zil_prove::ProveVerdict::Cancelled => ResultCategory::Cancelled,
        zil_prove::ProveVerdict::NoGoals
        | zil_prove::ProveVerdict::Incomplete
        | zil_prove::ProveVerdict::Refuted
        | zil_prove::ProveVerdict::CandidateCounterexample
        | zil_prove::ProveVerdict::SpecError
        | zil_prove::ProveVerdict::Stale
        | zil_prove::ProveVerdict::Failed => ResultCategory::SafeReject,
    };
    let counts = telemetry.elapsed();

    ProveReport {
        proved: Some(proved),
        diagnostics: Vec::new(),
        phase: Phase::Verify,
        status,
        seconds: start.elapsed().as_secs_f64(),
        sidecar_files,
        observed_inputs,
        verification_runs: 0,
        prover_calls: counts.prover_calls,
        external_solver_invocations: counts.external_solver_invocations,
    }
}

const PROOF_DEP_QUERY_KIND: &str = "proof_dep";

/// Synchronizes Layer-2 [`ObservedProofGoal`] records and tombstones into the
/// session's [`ObservedGraph`], STRICTLY gated on `graph.is_valid_for(snapshot_key)`.
///
/// Soundness invariants enforced here:
/// - If the Layer-1 observed graph is unavailable (e.g. after a disk semantic cache
///   hit or fail-closed purge) or bound to a different snapshot, this function fails
///   closed and does NOT publish partial proof nodes.
/// - Only goals whose EVERY record is unbounded-proved (`status_is_unbounded_proved`
///   and `origin != ProofOrigin::Uncovered`) are published as live (`value: Some(...)`).
///   Failed, uncovered, bounded-only, mixed-failure, or vanished goals that were
///   previously live are explicitly tombstoned (`value: None`).
/// - Layer-1 `FnBody` edges are recorded via `graph.observe_dimension` so every
///   `ObservedEdge` matches the producer's exact `dimension_fp` (including both
///   `Dimension::Signature` and `Dimension::Effects` for `fn_contract::` deps),
///   and Layer-2 formal dependency producers are published as `proof_dep` nodes at
///   the same revision without advancing `graph.current_revision()` past Layer-1.
pub(crate) fn sync_observed_proof_goals(
    graph: &mut ObservedGraph<Fingerprint>,
    snapshot_key: Fingerprint,
    scope_key: Fingerprint,
    module_name: &str,
    goals: &[ObservedProofGoal],
) {
    if !graph.is_valid_for(snapshot_key) {
        return;
    }

    let fn_nodes_by_name: HashMap<String, NodeKey> = graph
        .entries()
        .filter(|(k, e)| {
            k.kind == QueryKind::FnBody && k.context == scope_key && e.complete && e.value.is_some()
        })
        .map(|(k, _)| (k.def.name.clone(), k.clone()))
        .collect();
    let prev_proof_nodes: BTreeSet<NodeKey> = graph
        .entries()
        .filter(|(k, e)| {
            k.kind == QueryKind::ProofGoal
                && k.context == scope_key
                && k.def.logical_module == module_name
                && e.complete
                && e.value.is_some()
        })
        .map(|(k, _)| k.clone())
        .collect();
    let prev_dep_nodes: BTreeSet<NodeKey> = graph
        .entries()
        .filter(|(k, e)| {
            matches!(&k.kind, QueryKind::Custom(tag) if tag == PROOF_DEP_QUERY_KIND)
                && k.context == scope_key
                && k.def.logical_module == module_name
                && e.complete
                && e.value.is_some()
        })
        .map(|(k, _)| k.clone())
        .collect();

    // Group observed goals deterministically by `NodeKey` so multi-record goals
    // aggregate cleanly without silent overwrites.
    let mut grouped: BTreeMap<NodeKey, Vec<&ObservedProofGoal>> = BTreeMap::new();
    for g in goals {
        let goal_name = format!(
            "{}::{}::{}::{}::{}",
            g.goal_key.owner_def,
            g.goal_key.program_point,
            g.goal_key.obligation_kind,
            g.goal_key.path_id,
            g.goal_key.exit_phase
        );
        let node = NodeKey::new(
            DefKey::symbol(module_name, "proof", "goal", &goal_name),
            QueryKind::ProofGoal,
            scope_key,
        );
        grouped.entry(node).or_default().push(g);
    }

    // Retain ONLY goals where every single record is unbounded-proved.
    // Failed, uncovered, bounded-only, and mixed-failure goals are excluded from
    // live publication and tombstoned if previously live.
    let live_grouped: BTreeMap<NodeKey, Vec<&ObservedProofGoal>> = grouped
        .into_iter()
        .filter(|(_, records)| {
            !records.is_empty()
                && records.iter().all(|g| {
                    status_is_unbounded_proved(g.status) && g.origin != ProofOrigin::Uncovered
                })
        })
        .collect();

    // 1. Publish Layer-2 formal dependency producers (`proof_dep`) for live goals
    //    and tombstone obsolete `proof_dep` nodes so every ProofGoal edge resolves
    //    against a complete producer at the current snapshot revision.
    let mut active_dep_dims: BTreeMap<NodeKey, BTreeMap<Dimension, Fingerprint>> = BTreeMap::new();
    for records in live_grouped.values() {
        for g in records {
            for dep in &g.deps {
                let prod_node = NodeKey::new(
                    DefKey::symbol(module_name, "proof", "dep", &dep.producer_name),
                    QueryKind::Custom(PROOF_DEP_QUERY_KIND.to_owned()),
                    scope_key,
                );
                let dim = if dep.is_contract_only {
                    Dimension::ProofContract
                } else {
                    Dimension::PrivateProof
                };
                active_dep_dims
                    .entry(prod_node)
                    .or_default()
                    .insert(dim, dep.observed_fp);
            }
        }
    }
    for old_dep in &prev_dep_nodes {
        if !active_dep_dims.contains_key(old_dep) {
            graph.publish_tombstone(old_dep.clone(), tombstone_fingerprint());
        }
    }
    for (dep_node, dims) in &active_dep_dims {
        let mut h = FingerprintBuilder::new();
        h.update(b"zil.db.proof.dep.v1\0");
        for (dim, fp) in dims {
            h.update(&[*dim as u8]);
            h.update(&fp.0);
        }
        let dep_fp = h.digest();
        let _ = graph.publish(
            dep_node.clone(),
            dep_fp,
            ComputedNode {
                value: Some(dep_fp),
                dimensions: dims.clone(),
                edges: Vec::new(),
            },
        );
    }

    // 2. Tombstone previously published proof goals that disappeared, failed,
    //    became uncovered, or downgraded to bounded-only.
    for old_node in &prev_proof_nodes {
        if !live_grouped.contains_key(old_node) {
            graph.publish_tombstone(old_node.clone(), tombstone_fingerprint());
        }
    }

    // 3. Publish each live unbounded-proved goal with exact ProofContract /
    //    PrivateProof / Implementation dimensions and verified edges to both
    //    Layer-1 `FnBody` nodes (via `observe_dimension`) and `proof_dep` nodes.
    for (node, records) in live_grouped {
        let mut contract_h = FingerprintBuilder::new();
        contract_h.update(b"zil.db.proof.contract.v1\0");
        let mut result_h = FingerprintBuilder::new();
        result_h.update(b"zil.db.proof.result.v1\0");
        let mut slice_h = FingerprintBuilder::new();
        slice_h.update(b"zil.db.proof.slice.v1\0");

        let mut recorder = EdgeRecorder::new();
        for g in &records {
            contract_h.update(&g.contract_fp.0);
            result_h.update(&g.result_fp.0);
            slice_h.update(&g.dependency_slice_fp.0);
            for dep in &g.deps {
                if let Some(fname) = dep
                    .producer_name
                    .strip_prefix("fn_contract::")
                    .or_else(|| dep.producer_name.strip_prefix("fn_spec::"))
                    && let Some(fn_node) = fn_nodes_by_name.get(fname)
                {
                    graph.observe_dimension(fn_node, Dimension::Signature, &mut recorder);
                    graph.observe_dimension(fn_node, Dimension::Effects, &mut recorder);
                } else if let Some(fname) = dep
                    .producer_name
                    .strip_prefix("fn_body::")
                    .or_else(|| dep.producer_name.strip_prefix("fn_inline_body::"))
                    && let Some(fn_node) = fn_nodes_by_name.get(fname)
                {
                    graph.observe_dimension(fn_node, Dimension::Implementation, &mut recorder);
                    graph.observe_dimension(fn_node, Dimension::Signature, &mut recorder);
                }

                let prod_node = NodeKey::new(
                    DefKey::symbol(module_name, "proof", "dep", &dep.producer_name),
                    QueryKind::Custom(PROOF_DEP_QUERY_KIND.to_owned()),
                    scope_key,
                );
                let dim = if dep.is_contract_only {
                    Dimension::ProofContract
                } else {
                    Dimension::PrivateProof
                };
                graph.observe_dimension(&prod_node, dim, &mut recorder);
            }
        }

        let contract_fp = if records.len() == 1 {
            records[0].contract_fp
        } else {
            contract_h.digest()
        };
        let result_fp = if records.len() == 1 {
            records[0].result_fp
        } else {
            result_h.digest()
        };
        let slice_fp = if records.len() == 1 {
            records[0].dependency_slice_fp
        } else {
            slice_h.digest()
        };

        let mut dims = BTreeMap::new();
        dims.insert(Dimension::ProofContract, contract_fp);
        dims.insert(Dimension::PrivateProof, result_fp);
        dims.insert(Dimension::Implementation, slice_fp);

        let _ = graph.publish(
            node,
            slice_fp,
            ComputedNode {
                value: Some(result_fp),
                dimensions: dims,
                edges: recorder.finish(),
            },
        );
    }

    // Re-confirm snapshot binding remains anchored to `snapshot_key`.
    graph.bind_snapshot(snapshot_key);
}
