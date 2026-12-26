//! E7 opt-in semantic query snapshot (`SemanticQuerySnapshot`) and
//! `CompilationSession::semantic_query_snapshot` entry point.
//!
//! Design invariants:
//! - Strictly opt-in: ordinary `compile_*`, `check`, `build`, `prove`, and
//!   `diagnose` paths NEVER build or allocate a [`SemanticQuerySnapshot`].
//! - Strict safety separation: [`SemanticQuerySnapshot`] carries an explicit
//!   [`SemanticQueryStatus`] (`Verified`, `TypedUnverified`, `PartialWithErrors`)
//!   and NEVER substitutes for or forges a [`crate::VerifiedProgram`].
//! - Single-authority module resolution and input consistency: reuses C3's
//!   [`crate::InputView`], [`RecordedInputView`], `parse_cache`, and project
//!   module resolution (`ProjectManifest` / `resolve_file_module_with_input`).
//! - Incremental reuse & lifecycle: repeated queries on the same snapshot run
//!   in-memory with zero recompilation; repeated `semantic_query_snapshot` calls
//!   over unchanged observed inputs hit the session's bounded LRU cache with
//!   zero re-parsing/re-typechecking, while honoring cancellation, revision
//!   isolation, and invalidation on any observed file/symlink/candidate change.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use zil_base::{
    Diagnostic, FileId, Fingerprint, FingerprintBuilder, ModuleId, ResultCategory, SourceUnit,
};
use zil_typeck::semantic_index::{self, SemanticIndex, SemanticModuleInput};

pub use zil_typeck::semantic_index::{
    DefinitionResult, GenericInstantiation, HoverResult, SymbolId, SymbolKind, SymbolLocation,
    SymbolRecord, TypeQueryResult,
};

use crate::input_view::{InputConsistencyError, RecordedInputView, RecordedObservations};
use crate::{
    CompilationSession, CompileOptions, DiagnosticOutcome, FrontendResult, InputError, InputView,
    SourceIdentity, SourceOrigin, Stage, compute_diagnosis_snapshot_fp, embedded_std_source,
    normalize_input_path, project,
};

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
    /// Partial best-effort semantic index built despite parse, CT, or type
    /// errors in one or more modules or functions. Never grants safety admission.
    PartialWithErrors,
}

/// Options controlling [`CompilationSession::semantic_query_snapshot`].
#[derive(Clone, Debug, Default)]
pub struct SemanticQueryOptions {
    /// Underlying compiler options (target, limits, project manifest, cancellation token).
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
    /// Non-committable infrastructure failure (transient I/O fault, continuous
    /// input drift, or resource budget exhaustion). Editors MUST preserve any
    /// previously valid snapshot.
    NonCommittable {
        outcome: DiagnosticOutcome,
        diagnostics: Vec<Diagnostic>,
    },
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

    /// Looks up a declared symbol record by its stable [`SymbolId`].
    pub fn symbol_info(&self, id: &SymbolId) -> Option<&SymbolRecord> {
        self.index.symbol_info(id)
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

    /// Returns `true` iff this snapshot passed independent Layer-1 `zil-check` verification.
    pub const fn is_verified(&self) -> bool {
        matches!(self.status, SemanticQueryStatus::Verified)
    }
}

#[derive(Clone)]
pub(crate) struct CachedSemanticQuery {
    pub(crate) entry: PathBuf,
    pub(crate) options_fp: Fingerprint,
    pub(crate) observations: RecordedObservations,
    pub(crate) snapshot: Arc<SemanticQuerySnapshot>,
}

fn compute_query_options_fp(options: &SemanticQueryOptions) -> Fingerprint {
    let mut h = FingerprintBuilder::new();
    h.update(b"zil.driver.semantic_query.options.v1\0");
    h.update(&[u8::from(options.verify)]);
    h.update(&options.compile.limits.max_source_bytes.to_le_bytes());
    h.update(&options.compile.limits.max_tokens.to_le_bytes());
    h.update(&options.compile.limits.max_nodes.to_le_bytes());
    h.update(&options.compile.limits.max_call_depth.to_le_bytes());
    h.update(&options.compile.limits.max_analysis_steps.to_le_bytes());
    h.update(options.compile.target.triple.as_bytes());
    h.update(b"\0");
    if let Some(proj) = options.compile.project.as_deref() {
        h.update(proj.fingerprint.0.as_slice());
    }
    h.digest()
}

struct LoadedSemanticModule {
    logical_path: String,
    fs_path: Option<PathBuf>,
    file_id: FileId,
    text: Arc<str>,
    ast: Arc<zil_syntax::ast::Module>,
}

impl CompilationSession {
    /// Builds or incrementally reuses an opt-in [`SemanticQuerySnapshot`] over
    /// an immutable [`InputView`] snapshot (E7).
    ///
    /// - Reuses cached snapshots with zero re-parse/re-typecheck when every
    ///   observed path, canonicalization, directory, and file fingerprint still
    ///   matches `input`.
    /// - Tolerates local parse and type errors (`SemanticQueryStatus::PartialWithErrors`)
    ///   while strictly separating partial indices from independently verified
    ///   programs (`SemanticQueryStatus::Verified`).
    /// - Honors [`CompileOptions::cancellation`] and C3 snapshot consistency /
    ///   transient I/O non-committability guarantees.
    pub fn semantic_query_snapshot(
        &mut self,
        entry: &Path,
        input: &dyn InputView,
        options: &SemanticQueryOptions,
    ) -> SemanticQueryOutcome {
        const MAX_DRIFT_RETRIES: usize = 2;

        if options.compile.cancellation.is_cancelled() {
            return SemanticQueryOutcome::Cancelled;
        }

        let revision = input.revision();
        let options_fp = compute_query_options_fp(options);
        let canon_entry_hint = input.canonicalize(entry);

        // Fast-path cache lookup: validate ONLY the paths previously observed for
        // `(canon_entry_hint, options_fp)` against `input`.
        if self.capacity > 0
            && let Some(pos) = self
                .semantic_query_cache
                .iter()
                .position(|c| c.entry == canon_entry_hint && c.options_fp == options_fp)
        {
            let obs_ok = self.semantic_query_cache[pos]
                .observations
                .verify_against(input);
            match obs_ok {
                Ok(()) => {
                    if let Some(mut hit) = self.semantic_query_cache.remove(pos) {
                        let out = if hit.snapshot.revision == revision {
                            Arc::clone(&hit.snapshot)
                        } else {
                            // Observed inputs are byte-for-byte identical; only an unrelated
                            // workspace edit bumped `revision`. Reuse the shared `Arc<SemanticIndex>`
                            // with zero re-parse/re-typecheck and bind the current revision.
                            let snap_fp = compute_diagnosis_snapshot_fp(
                                &hit.snapshot.entry,
                                revision,
                                &hit.snapshot.sources,
                                &hit.snapshot.probed_missing_paths,
                            );
                            let updated = Arc::new(SemanticQuerySnapshot {
                                entry: hit.snapshot.entry.clone(),
                                revision,
                                snapshot_fingerprint: snap_fp,
                                status: hit.snapshot.status,
                                sources: hit.snapshot.sources.clone(),
                                probed_missing_paths: hit.snapshot.probed_missing_paths.clone(),
                                diagnostics: hit.snapshot.diagnostics.clone(),
                                path_to_file: hit.snapshot.path_to_file.clone(),
                                index: Arc::clone(&hit.snapshot.index),
                            });
                            hit.snapshot = Arc::clone(&updated);
                            updated
                        };
                        self.semantic_query_cache.push_back(hit);
                        return SemanticQueryOutcome::Ready {
                            snapshot: out,
                            reused: true,
                        };
                    }
                }
                Err(InputConsistencyError::Io(path, msg)) => {
                    return SemanticQueryOutcome::NonCommittable {
                        outcome: DiagnosticOutcome::InternalError,
                        diagnostics: vec![InputConsistencyError::Io(path, msg).into_diagnostic()],
                    };
                }
                Err(InputConsistencyError::Drift(_)) => {
                    // Inputs changed since cached snapshot; fall through to rebuild.
                }
            }
        }

        for attempt in 0..=MAX_DRIFT_RETRIES {
            if options.compile.cancellation.is_cancelled() {
                return SemanticQueryOutcome::Cancelled;
            }

            let recorded = RecordedInputView::new(input);
            let canon_entry = recorded.canonicalize(entry);
            let mut sources: BTreeMap<FileId, SourceIdentity> = BTreeMap::new();
            let mut path_to_file: BTreeMap<PathBuf, FileId> = BTreeMap::new();
            let mut probed_missing_paths: BTreeSet<PathBuf> = BTreeSet::new();
            let mut diagnostics: Vec<Diagnostic> = Vec::new();
            let mut had_parse_error = false;

            let entry_src = match recorded
                .read_file(&canon_entry, options.compile.limits.max_source_bytes)
            {
                Ok(src) => src,
                Err(err) => {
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
                    match recorded.verify_consistent() {
                        Ok(()) => {}
                        Err(InputConsistencyError::Drift(_)) if attempt < MAX_DRIFT_RETRIES => {
                            continue;
                        }
                        Err(ce) => {
                            return SemanticQueryOutcome::NonCommittable {
                                outcome: DiagnosticOutcome::InternalError,
                                diagnostics: vec![ce.into_diagnostic()],
                            };
                        }
                    }
                    diagnostics.push(err.into_diagnostic(&canon_entry));
                    let snap_fp = compute_diagnosis_snapshot_fp(
                        &canon_entry,
                        revision,
                        &sources,
                        &probed_missing_paths,
                    );
                    let snapshot = Arc::new(SemanticQuerySnapshot {
                        entry: canon_entry.clone(),
                        revision,
                        snapshot_fingerprint: snap_fp,
                        status: SemanticQueryStatus::PartialWithErrors,
                        sources,
                        probed_missing_paths,
                        diagnostics,
                        path_to_file,
                        index: Arc::new(SemanticIndex::default()),
                    });
                    self.store_semantic_query_cache(
                        canon_entry,
                        options_fp,
                        recorded.observations(),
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
            let entry_ast = match self.parse_cached(
                &entry_unit,
                &options.compile,
                &mut dummy_report,
                &mut |_| {},
            ) {
                Ok(ast) => Some(ast),
                Err(diags) => {
                    had_parse_error = true;
                    diagnostics.extend(diags);
                    None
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
            let mut by_logical: HashMap<String, usize> = HashMap::new();
            let mut next_id = 1u32;

            if let Some(ast) = entry_ast {
                loaded.push(LoadedSemanticModule {
                    logical_path: String::new(),
                    fs_path: Some(canon_entry.clone()),
                    file_id: FileId(0),
                    text: Arc::clone(&entry_src.text),
                    ast,
                });
                by_logical.insert(String::new(), 0);
            }

            let mut cursor = 0usize;
            let mut non_committable_io: Option<(DiagnosticOutcome, Diagnostic)> = None;
            while cursor < loaded.len() {
                if options.compile.cancellation.is_cancelled() {
                    return SemanticQueryOutcome::Cancelled;
                }
                let raw_imports: Vec<(Vec<String>, zil_base::Span)> = loaded[cursor]
                    .ast
                    .items
                    .iter()
                    .filter_map(|item| match &item.kind {
                        zil_syntax::ast::ItemKind::Import(imp) => {
                            Some((imp.path.clone(), item.span))
                        }
                        _ => None,
                    })
                    .collect();
                let importer_fs = loaded[cursor].fs_path.clone();
                cursor += 1;

                for (imp_path, imp_span) in raw_imports {
                    if imp_path.len() == 2
                        && imp_path[0] == "std"
                        && (imp_path[1] == "meta" || imp_path[1] == "syntax")
                    {
                        continue;
                    }
                    let logical = imp_path.join(".");
                    if by_logical.contains_key(&logical) {
                        continue;
                    }

                    let (file_id, mod_id) = (FileId(next_id), ModuleId(next_id));
                    let (unit, fs_path, origin, version, fp, text_arc) = if imp_path
                        .first()
                        .map(String::as_str)
                        == Some("std")
                    {
                        let Some((virtual_path, text)) =
                            embedded_std_source(&imp_path[1..], &options.compile.target)
                        else {
                            continue;
                        };
                        if text.len() > options.compile.limits.max_source_bytes {
                            non_committable_io = Some((
                                DiagnosticOutcome::ResourceLimit,
                                Diagnostic::limit(
                                    zil_base::Phase::Parse,
                                    "source exceeds max_source_bytes limit",
                                    None,
                                ),
                            ));
                            break;
                        }
                        let u = SourceUnit::new(file_id, mod_id, virtual_path, text.to_owned());
                        let fp = u.fingerprint();
                        let t_arc: Arc<str> = Arc::from(text);
                        (u, None, SourceOrigin::EmbeddedStd, None, fp, t_arc)
                    } else {
                        let resolved_path = if let Some(proj) = options.compile.project.as_deref()
                            && let Some(imp_fs) = importer_fs.as_deref()
                        {
                            proj.resolve_with_input(
                                imp_fs,
                                &imp_path,
                                imp_span,
                                &recorded,
                                &mut probed_missing_paths,
                            )
                            .ok()
                        } else {
                            project::resolve_file_module_with_input(
                                &entry_dir,
                                &imp_path,
                                imp_span,
                                &recorded,
                                &mut probed_missing_paths,
                            )
                            .ok()
                        };
                        let Some(mod_file) = resolved_path else {
                            continue;
                        };
                        let canon = recorded.canonicalize(&mod_file);
                        let src_data = match recorded
                            .read_file(&canon, options.compile.limits.max_source_bytes)
                        {
                            Ok(s) => s,
                            Err(err) => {
                                let diag = err.clone().into_diagnostic(&canon);
                                if matches!(err, InputError::Io(_) | InputError::ResourceLimit(_)) {
                                    let outcome =
                                        DiagnosticOutcome::from_result_category(diag.category);
                                    non_committable_io = Some((outcome, diag));
                                    break;
                                }
                                had_parse_error = true;
                                diagnostics.push(diag);
                                continue;
                            }
                        };
                        let display = canon.to_string_lossy().into_owned();
                        let u = SourceUnit::new(
                            file_id,
                            mod_id,
                            display,
                            src_data.text.as_ref().to_owned(),
                        );
                        (
                            u,
                            Some(canon),
                            src_data.origin,
                            src_data.version,
                            src_data.fingerprint,
                            src_data.text,
                        )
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

                    match self.parse_cached(&unit, &options.compile, &mut dummy_report, &mut |_| {})
                    {
                        Ok(ast) => {
                            let idx = loaded.len();
                            by_logical.insert(logical.clone(), idx);
                            loaded.push(LoadedSemanticModule {
                                logical_path: logical,
                                fs_path,
                                file_id,
                                text: text_arc,
                                ast,
                            });
                        }
                        Err(diags) => {
                            had_parse_error = true;
                            diagnostics.extend(diags);
                        }
                    }
                }
                if non_committable_io.is_some() {
                    break;
                }
            }

            if let Some((outcome, diag)) = non_committable_io {
                return SemanticQueryOutcome::NonCommittable {
                    outcome,
                    diagnostics: vec![diag],
                };
            }

            if options.compile.cancellation.is_cancelled() {
                return SemanticQueryOutcome::Cancelled;
            }

            match recorded.verify_consistent() {
                Ok(()) => {}
                Err(InputConsistencyError::Drift(_)) if attempt < MAX_DRIFT_RETRIES => {
                    continue;
                }
                Err(ce) => {
                    return SemanticQueryOutcome::NonCommittable {
                        outcome: DiagnosticOutcome::InternalError,
                        diagnostics: vec![ce.into_diagnostic()],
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
                })
                .collect();

            let typeck_limits = zil_typeck::Limits::default();
            let mut index = match semantic_index::build_semantic_index(
                &sem_inputs,
                typeck_limits,
                Some(&options.compile.cancellation),
            ) {
                Ok(idx) => idx,
                Err(diags) => {
                    if options.compile.cancellation.is_cancelled()
                        || diags
                            .iter()
                            .any(|d| d.category == ResultCategory::Cancelled)
                    {
                        return SemanticQueryOutcome::Cancelled;
                    }
                    return SemanticQueryOutcome::NonCommittable {
                        outcome: DiagnosticOutcome::InternalError,
                        diagnostics: diags,
                    };
                }
            };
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
                let check_consistent = || recorded.verify_consistent();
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
                    FrontendResult::Ready { .. } => {
                        status = SemanticQueryStatus::Verified;
                    }
                    FrontendResult::Stopped(rep) => {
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

            match recorded.verify_consistent() {
                Ok(()) => {}
                Err(InputConsistencyError::Drift(_)) if attempt < MAX_DRIFT_RETRIES => {
                    continue;
                }
                Err(ce) => {
                    return SemanticQueryOutcome::NonCommittable {
                        outcome: DiagnosticOutcome::InternalError,
                        diagnostics: vec![ce.into_diagnostic()],
                    };
                }
            }

            let snap_fp = compute_diagnosis_snapshot_fp(
                &canon_entry,
                revision,
                &sources,
                &probed_missing_paths,
            );
            let snapshot = Arc::new(SemanticQuerySnapshot {
                entry: canon_entry.clone(),
                revision,
                snapshot_fingerprint: snap_fp,
                status,
                sources,
                probed_missing_paths,
                diagnostics,
                path_to_file,
                index: Arc::new(index),
            });
            self.store_semantic_query_cache(
                canon_entry,
                options_fp,
                recorded.observations(),
                Arc::clone(&snapshot),
            );
            return SemanticQueryOutcome::Ready {
                snapshot,
                reused: false,
            };
        }

        unreachable!("semantic_query_snapshot retry loop always returns on final attempt")
    }

    fn store_semantic_query_cache(
        &mut self,
        entry: PathBuf,
        options_fp: Fingerprint,
        observations: RecordedObservations,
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
