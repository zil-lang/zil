use super::protocol::navigation::{
    Answer, Hit, Kind, ProjectedCodeAction, ProjectedDocumentSymbol, ProjectedInlayHint,
    ProjectedSignatureHelp, ProjectedSignatureInfo, ProjectedSignatureParam, ProjectedTextEdit,
    ProjectedWorkspaceSymbol, Query, QueryError, completion, selection,
};
use super::scheduler::ActiveJobKind;
use lsp_server::ErrorCode;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use zil_base::{FileId, Fingerprint, Span};
use zil_driver::semantic_query::{DocumentSymbolInfo, SemanticToken, SymbolId};
use zil_driver::{
    ActiveVerifyPhase, CompileOptions, DiagnosticOutcome, DiagnosticReport, GenericInstantiation,
    InputView, MemoizedInputView, OverlayInputView, QuickFixApplicability, RenameRejectReason,
    SemanticQueryOptions, SemanticQueryOutcome, SemanticQuerySnapshot, SnapshotFreshness,
    SourceIdentity, VerifiedTextEdit, code_actions_for_snapshot, normalize_input_path,
    verify_rename_plan,
};
use zil_ide::{DiskChange, Document, EditorSession};

pub type DocCache = BTreeMap<(Fingerprint, FileId), Arc<Document>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueryActivity {
    pub job_kind: Option<ActiveJobKind>,
    pub verify_phase: ActiveVerifyPhase,
}

impl Default for QueryActivity {
    fn default() -> Self {
        Self {
            job_kind: None,
            verify_phase: ActiveVerifyPhase::Idle,
        }
    }
}

struct PublishedEntry {
    snapshot: Arc<SemanticQuerySnapshot>,
    adopted: bool,
}

#[derive(Default)]
struct SnapshotStore {
    revision: u64,
    config: Option<Arc<CompileOptions>>,
    entries: BTreeMap<String, PublishedEntry>,
}

/// Thread-safe cache of same-revision immutable [`SemanticQuerySnapshot`]s shared
/// between the compiler worker (publisher / fallback builder) and the foreground
/// LSP event loop (lock-free query evaluator).
#[derive(Default)]
pub struct SharedSnapshots {
    inner: Mutex<SnapshotStore>,
}

// Equal labels can refer to different declarations under different entry roots.
#[derive(PartialEq)]
struct Candidate {
    hit: Hit,
    declaration: Option<(String, Fingerprint, usize, usize)>,
    ty: Option<String>,
    instance: Option<GenericInstantiation>,
}

enum RootOutcome {
    NotInRoot,
    Empty,
    Hit(Candidate),
}

fn required_roots(q: &Query) -> Option<&BTreeSet<String>> {
    match q.kind {
        Kind::References { .. } | Kind::Rename { .. } | Kind::WorkspaceSymbol { .. } => {
            q.entries.as_deref()
        }
        _ => q
            .entries
            .as_deref()
            .filter(|roots| !roots.contains(&q.path)),
    }
}

fn is_refactor_query(kind: &Kind) -> bool {
    matches!(
        kind,
        Kind::References { .. } | Kind::Rename { .. } | Kind::CodeAction { .. }
    )
}

fn is_workspace_symbol_query(kind: &Kind) -> bool {
    matches!(kind, Kind::WorkspaceSymbol { .. })
}

fn project_doc_symbol(
    doc: &Document,
    info: &DocumentSymbolInfo,
) -> Option<ProjectedDocumentSymbol> {
    let range = selection(doc, info.full_span.start..info.full_span.end)?;
    let sel_start = info
        .selection_span
        .start
        .clamp(info.full_span.start, info.full_span.end);
    let sel_end = info.selection_span.end.clamp(sel_start, info.full_span.end);
    let selection_range = selection(doc, sel_start..sel_end)
        .filter(|sr| sr.start >= range.start && sr.end <= range.end)
        .unwrap_or(range);
    let children = info
        .children
        .iter()
        .filter_map(|child| project_doc_symbol(doc, child))
        .collect();
    Some(ProjectedDocumentSymbol {
        name: info.name.clone(),
        detail: info.detail.clone(),
        kind: info.kind,
        range,
        selection_range,
        children,
    })
}

fn encode_semantic_tokens_utf16(doc: &Document, tokens: &[SemanticToken]) -> Vec<u32> {
    let text = doc.text();
    let mut data = Vec::with_capacity(tokens.len() * 5);
    let mut prev_line = 0u32;
    let mut prev_start = 0u32;
    let mut prev_end: Option<(u32, u32)> = None;

    let mut emit_segment = |start_byte: usize, end_byte: usize, token_type: u32, modifiers: u32| {
        if start_byte >= end_byte {
            return;
        }
        let (Some(start_pos), Some(end_pos)) = (doc.position(start_byte), doc.position(end_byte))
        else {
            return;
        };
        if start_pos.line != end_pos.line || end_pos.character <= start_pos.character {
            return;
        }
        if let Some((last_line, last_char)) = prev_end
            && (start_pos.line < last_line
                || (start_pos.line == last_line && start_pos.character < last_char))
        {
            return;
        }
        let delta_line = start_pos.line - prev_line;
        let delta_start = if delta_line == 0 {
            start_pos.character - prev_start
        } else {
            start_pos.character
        };
        let length = end_pos.character - start_pos.character;
        data.push(delta_line);
        data.push(delta_start);
        data.push(length);
        data.push(token_type);
        data.push(modifiers);
        prev_line = start_pos.line;
        prev_start = start_pos.character;
        prev_end = Some((end_pos.line, end_pos.character));
    };

    for tok in tokens {
        let start = tok.span.start;
        let end = tok.span.end;
        if start >= end || end > text.len() {
            continue;
        }
        let tt = tok.token_type as u32;
        let mods = tok.modifiers;
        let (Some(sp), Some(ep)) = (doc.position(start), doc.position(end)) else {
            continue;
        };
        if sp.line == ep.line {
            emit_segment(start, end, tt, mods);
        } else if let Some(slice) = text.get(start..end) {
            let mut offset = start;
            for line_part in slice.split('\n') {
                let trimmed = line_part.trim_end_matches('\r');
                if !trimmed.is_empty() {
                    emit_segment(offset, offset + trimmed.len(), tt, mods);
                }
                offset += line_part.len() + 1;
            }
        }
    }
    data
}

fn cached_document<'a>(
    docs: &'a mut DocCache,
    q: &Query,
    snapshot: &SemanticQuerySnapshot,
    file: FileId,
) -> Option<&'a Arc<Document>> {
    use std::collections::btree_map::Entry::*;
    let doc = match docs.entry((snapshot.snapshot_fingerprint, file)) {
        Occupied(item) => item.into_mut(),
        Vacant(item) => item.insert(q.input.source_document(snapshot.source(file)?)?),
    };
    Some(doc)
}

fn lookup_in_snapshot(
    snapshot: &SemanticQuerySnapshot,
    docs: &mut DocCache,
    q: &Query,
    file: FileId,
) -> Result<Option<Candidate>, QueryError> {
    let (hit, target, ty, instance) = match &q.kind {
        Kind::Completion(_)
        | Kind::References { .. }
        | Kind::Rename { .. }
        | Kind::CodeAction { .. }
        | Kind::WorkspaceSymbol { .. } => return Ok(None),
        Kind::Definition => {
            let Some(d) = snapshot.definition_at(file, q.offset) else {
                return Ok(None);
            };
            if d.origin_span.file != file {
                return Ok(None);
            }
            let span = d.target.selection_span;
            let Some(doc) = cached_document(docs, q, snapshot, span.file) else {
                return Ok(None);
            };
            let Some(range) = selection(doc, span.start..span.end) else {
                return Ok(None);
            };
            let Some(src) = snapshot.source(span.file) else {
                return Ok(None);
            };
            (
                Hit::Definition {
                    path: src.display_path.clone(),
                    range,
                },
                Some(d.target),
                None,
                d.instantiation,
            )
        }
        Kind::Hover => {
            let Some(h) = snapshot.hover_at(file, q.offset) else {
                return Ok(None);
            };
            if h.span.file != file {
                return Ok(None);
            }
            let Some(doc) = cached_document(docs, q, snapshot, file) else {
                return Ok(None);
            };
            let Some(range) = selection(doc, h.span.start..h.span.end) else {
                return Ok(None);
            };
            (
                Hit::Hover {
                    label: h.label,
                    range,
                },
                h.definition,
                Some(h.ty),
                h.instantiation,
            )
        }
        Kind::PrepareRename => {
            let prep = match snapshot.prepare_rename_at(file, q.offset) {
                Ok(p) => p,
                Err(
                    RenameRejectReason::NoSymbolAtCursor
                    | RenameRejectReason::ReadOnlySymbol(_)
                    | RenameRejectReason::TargetFileNotInProject,
                ) => return Ok(None),
                Err(RenameRejectReason::Cancelled) => {
                    return Err(ErrorCode::RequestCanceled.into());
                }
                Err(other) => {
                    return Err(QueryError::new(ErrorCode::InvalidParams, other.message()));
                }
            };
            let Some(doc) = cached_document(docs, q, snapshot, file) else {
                return Ok(None);
            };
            let Some(range) = selection(doc, prep.span.start..prep.span.end) else {
                return Ok(None);
            };
            let decl = snapshot
                .source(prep.target.record.location.file)
                .map(|src| {
                    let sel = prep.target.record.location.selection_span;
                    (
                        src.display_path.clone(),
                        src.fingerprint,
                        sel.start,
                        sel.end,
                    )
                });
            return Ok(Some(Candidate {
                hit: Hit::PrepareRename {
                    range,
                    placeholder: prep.placeholder,
                },
                declaration: decl,
                ty: None,
                instance: None,
            }));
        }
        Kind::SignatureHelp => {
            let Some(sh) = snapshot.signature_help_at(file, q.offset) else {
                return Ok(None);
            };
            let decl = sh.signatures.first().and_then(|s| s.declaration.clone());
            let projected = ProjectedSignatureHelp {
                signatures: sh
                    .signatures
                    .into_iter()
                    .map(|sig| ProjectedSignatureInfo {
                        label: sig.label,
                        parameters: sig
                            .parameters
                            .into_iter()
                            .map(|p| ProjectedSignatureParam {
                                label: p.label,
                                utf16_start: p.utf16_start,
                                utf16_end: p.utf16_end,
                            })
                            .collect(),
                    })
                    .collect(),
                active_signature: sh.active_signature,
                active_parameter: sh.active_parameter,
            };
            (Hit::SignatureHelp(projected), decl, None, None)
        }
        Kind::InlayHint {
            end_offset,
            options,
        } => {
            let hints = snapshot
                .inlay_hints_in_range(file, q.offset, *end_offset, *options, Some(&q.cancel))
                .map_err(|_| QueryError::from(ErrorCode::RequestCanceled))?;
            let Some(doc) = cached_document(docs, q, snapshot, file) else {
                return Ok(None);
            };
            let projected: Vec<ProjectedInlayHint> = hints
                .into_iter()
                .filter_map(|h| {
                    let pos = doc.position(h.offset)?;
                    Some(ProjectedInlayHint {
                        position: lsp_types::Position::new(pos.line, pos.character),
                        label: h.label,
                        kind: h.kind,
                        padding_left: h.padding_left,
                        padding_right: h.padding_right,
                    })
                })
                .collect();
            return Ok(Some(Candidate {
                hit: Hit::InlayHints(projected),
                declaration: None,
                ty: None,
                instance: None,
            }));
        }
        Kind::DocumentSymbol => {
            let Some(doc) = cached_document(docs, q, snapshot, file) else {
                return Ok(None);
            };
            let syms = snapshot.document_symbols(file);
            let projected: Vec<ProjectedDocumentSymbol> = syms
                .iter()
                .filter_map(|s| project_doc_symbol(doc, s))
                .collect();
            return Ok(Some(Candidate {
                hit: Hit::DocumentSymbols(projected),
                declaration: None,
                ty: None,
                instance: None,
            }));
        }
        Kind::SemanticTokens { range } => {
            let tokens = snapshot
                .semantic_tokens_for_file(file, *range, Some(&q.cancel))
                .map_err(|_| QueryError::from(ErrorCode::RequestCanceled))?;
            let Some(doc) = cached_document(docs, q, snapshot, file) else {
                return Ok(None);
            };
            let data = encode_semantic_tokens_utf16(doc, &tokens);
            return Ok(Some(Candidate {
                hit: Hit::SemanticTokens(data),
                declaration: None,
                ty: None,
                instance: None,
            }));
        }
    };
    let declaration = if let Some(target) = target {
        let span = target.selection_span;
        if target.file != span.file {
            return Ok(None);
        }
        let Some(source) = snapshot.source(span.file) else {
            return Ok(None);
        };
        Some((
            source.display_path.clone(),
            source.fingerprint,
            span.start,
            span.end,
        ))
    } else {
        None
    };
    Ok(Some(Candidate {
        hit,
        declaration,
        ty,
        instance,
    }))
}

fn evaluate_root(
    snapshot: &SemanticQuerySnapshot,
    docs: &mut DocCache,
    q: &Query,
) -> Result<RootOutcome, QueryError> {
    let Some(file) = snapshot.file_id_for_path(Path::new(&q.path)) else {
        return Ok(RootOutcome::NotInRoot);
    };
    // A partial snapshot can answer completion even if the cursor has no navigation hit.
    if !snapshot
        .source(file)
        .is_some_and(|src| src.path == Path::new(&q.path) && src.display_path == q.path)
    {
        return Err(ErrorCode::ContentModified.into());
    }
    let doc = cached_document(docs, q, snapshot, file)
        .ok_or(ErrorCode::ContentModified)?
        .clone();
    let candidate = if let Kind::Completion(trigger) = q.kind {
        let projected = completion::project(q, snapshot, file, &doc, trigger)?;
        if q.cancel.is_cancelled() || q.config.cancellation.is_cancelled() {
            return Err(ErrorCode::RequestCanceled.into());
        }
        projected.map(|result| Candidate {
            hit: Hit::Completion(result),
            declaration: None,
            ty: None,
            instance: None,
        })
    } else {
        lookup_in_snapshot(snapshot, docs, q, file)?
    };
    Ok(match candidate {
        Some(hit) => RootOutcome::Hit(hit),
        None => RootOutcome::Empty,
    })
}

fn combine_candidate(answer: &mut Option<Candidate>, hit: Candidate) -> bool {
    if answer.as_ref().is_some_and(|prior| {
        prior != &hit || matches!(&hit.hit, Hit::Completion(p) if p.has_unresolved_origin())
    }) {
        return false;
    }
    *answer = Some(hit);
    true
}

fn project_verified_edits(
    snapshot: &SemanticQuerySnapshot,
    docs: &mut DocCache,
    q: &Query,
    edits: &[VerifiedTextEdit],
) -> Result<Vec<ProjectedTextEdit>, QueryError> {
    let mut projected = Vec::with_capacity(edits.len());
    for edit in edits {
        let src = snapshot
            .source(edit.file)
            .ok_or(ErrorCode::ContentModified)?;
        let doc =
            cached_document(docs, q, snapshot, edit.file).ok_or(ErrorCode::ContentModified)?;
        let range =
            selection(doc, edit.span.start..edit.span.end).ok_or(ErrorCode::ContentModified)?;
        projected.push(ProjectedTextEdit {
            path: src.display_path.clone(),
            range,
            new_text: edit.new_text.clone(),
        });
    }
    Ok(projected)
}

fn evaluate_refactor_roots(
    snap_pairs: &[(String, Arc<SemanticQuerySnapshot>)],
    view: &dyn InputView,
    docs: &mut DocCache,
    q: &Query,
) -> Answer {
    let max_source_bytes = q.config.limits.max_source_bytes;
    let mut sidecar_docs: BTreeMap<PathBuf, Arc<Document>> = BTreeMap::new();
    let project_path_range = |docs: &mut DocCache,
                              sidecars: &mut BTreeMap<PathBuf, Arc<Document>>,
                              snap: &SemanticQuerySnapshot,
                              fid: FileId,
                              path: &Path,
                              start: usize,
                              end: usize|
     -> Option<(String, lsp_types::Range)> {
        let norm = normalize_input_path(path);
        if let Some(src) = snap
            .source(fid)
            .filter(|s| normalize_input_path(&s.path) == norm)
        {
            let doc = cached_document(docs, q, snap, fid)?;
            let rng = selection(doc, start..end)?;
            return Some((src.display_path.clone(), rng));
        }
        let doc = if let Some(existing) = sidecars.get(&norm) {
            Arc::clone(existing)
        } else {
            let loaded = view
                .read_file(path, max_source_bytes)
                .or_else(|_| view.read_file(&norm, max_source_bytes))
                .ok()?;
            let d = Arc::new(Document::detached(
                loaded.version.unwrap_or(0),
                loaded.text.to_string(),
            ));
            sidecars.insert(norm.clone(), Arc::clone(&d));
            d
        };
        let rng = selection(&doc, start..end)?;
        let display_path = snap
            .sources
            .values()
            .find(|s| normalize_input_path(&s.path.with_extension("zilp")) == norm)
            .map(|s| {
                Path::new(&s.display_path)
                    .with_extension("zilp")
                    .display()
                    .to_string()
            })
            .unwrap_or_else(|| path.display().to_string());
        Some((display_path, rng))
    };

    match &q.kind {
        Kind::References {
            include_declaration,
        } => {
            let mut decl_key: Option<(PathBuf, Fingerprint, usize, usize)> = None;
            type OccKey = (String, u32, u32, u32, u32);
            let mut occ_map: BTreeMap<OccKey, (String, lsp_types::Range)> = BTreeMap::new();
            let mut participating_indices = BTreeSet::new();

            for (idx, (_, snap)) in snap_pairs.iter().enumerate() {
                if q.cancel.is_cancelled() || q.config.cancellation.is_cancelled() {
                    return Err(ErrorCode::RequestCanceled.into());
                }
                let Some(file) = snap.file_id_for_path(Path::new(&q.path)) else {
                    continue;
                };
                if !snap
                    .source(file)
                    .is_some_and(|src| src.path == Path::new(&q.path) && src.display_path == q.path)
                {
                    return Err(ErrorCode::ContentModified.into());
                }
                participating_indices.insert(idx);
                let Some(res) = snap.references_with_input(
                    view,
                    max_source_bytes,
                    file,
                    q.offset,
                    *include_declaration,
                ) else {
                    return Ok(None);
                };
                let sel = res.target.record.location.selection_span;
                let key = (
                    normalize_input_path(&res.declaration_path),
                    res.declaration_fingerprint,
                    sel.start,
                    sel.end,
                );
                if let Some(prev) = &decl_key {
                    if prev != &key {
                        return Ok(None);
                    }
                } else {
                    decl_key = Some(key);
                }
                for r in res.references {
                    let Some((display_path, rng)) = project_path_range(
                        docs,
                        &mut sidecar_docs,
                        snap,
                        r.file,
                        &r.path,
                        r.span.start,
                        r.span.end,
                    ) else {
                        continue;
                    };
                    let dedup_key = (
                        display_path.clone(),
                        rng.start.line,
                        rng.start.character,
                        rng.end.line,
                        rng.end.character,
                    );
                    occ_map.insert(dedup_key, (display_path, rng));
                }
            }

            // Cross-entry reachability: if the symbol is declared in a shared dependency
            // `decl_path`, also collect references in sibling entries that import `decl_path`
            // even if they do not import `q.path`.
            if let Some((ref decl_path, decl_fp, decl_start, decl_end)) = decl_key {
                for (idx, (_, snap)) in snap_pairs.iter().enumerate() {
                    if participating_indices.contains(&idx) {
                        continue;
                    }
                    if q.cancel.is_cancelled() || q.config.cancellation.is_cancelled() {
                        return Err(ErrorCode::RequestCanceled.into());
                    }
                    let Some(dfid) = snap.file_id_for_path(decl_path) else {
                        continue;
                    };
                    if snap.source(dfid).is_none_or(|s| s.fingerprint != decl_fp) {
                        continue;
                    }
                    let Some(res) = snap.references_with_input(
                        view,
                        max_source_bytes,
                        dfid,
                        decl_start,
                        *include_declaration,
                    ) else {
                        continue;
                    };
                    let sel = res.target.record.location.selection_span;
                    if normalize_input_path(&res.declaration_path) != *decl_path
                        || res.declaration_fingerprint != decl_fp
                        || sel.start != decl_start
                        || sel.end != decl_end
                    {
                        continue;
                    }
                    for r in res.references {
                        let Some((display_path, rng)) = project_path_range(
                            docs,
                            &mut sidecar_docs,
                            snap,
                            r.file,
                            &r.path,
                            r.span.start,
                            r.span.end,
                        ) else {
                            continue;
                        };
                        let dedup_key = (
                            display_path.clone(),
                            rng.start.line,
                            rng.start.character,
                            rng.end.line,
                            rng.end.character,
                        );
                        occ_map.insert(dedup_key, (display_path, rng));
                    }
                }
            }

            if decl_key.is_none() {
                return Ok(None);
            }
            Ok(Some(Hit::References(occ_map.into_values().collect())))
        }
        Kind::Rename { new_name } => {
            let mut decl_key: Option<(PathBuf, Fingerprint, usize, usize)> = None;
            let mut root_plans: Vec<(String, Arc<SemanticQuerySnapshot>, zil_driver::RenamePlan)> =
                Vec::new();
            let mut participating_indices = BTreeSet::new();

            for (idx, (root, snap)) in snap_pairs.iter().enumerate() {
                if q.cancel.is_cancelled() || q.config.cancellation.is_cancelled() {
                    return Err(ErrorCode::RequestCanceled.into());
                }
                let Some(file) = snap.file_id_for_path(Path::new(&q.path)) else {
                    continue;
                };
                if !snap
                    .source(file)
                    .is_some_and(|src| src.path == Path::new(&q.path) && src.display_path == q.path)
                {
                    return Err(ErrorCode::ContentModified.into());
                }
                participating_indices.insert(idx);
                let plan = match snap.plan_rename_with_input(
                    view,
                    max_source_bytes,
                    file,
                    q.offset,
                    new_name,
                ) {
                    Ok(p) => p,
                    Err(RenameRejectReason::Cancelled) => {
                        return Err(ErrorCode::RequestCanceled.into());
                    }
                    Err(reason) => {
                        return Err(QueryError::new(ErrorCode::InvalidParams, reason.message()));
                    }
                };
                let sel = plan.target.record.location.selection_span;
                let key = (
                    normalize_input_path(&plan.declaration_path),
                    plan.declaration_fingerprint,
                    sel.start,
                    sel.end,
                );
                if let Some(prev) = &decl_key {
                    if prev != &key {
                        return Err(QueryError::new(
                            ErrorCode::InvalidParams,
                            RenameRejectReason::CrossFileAmbiguity(
                                "entries disagree on symbol declaration".into(),
                            )
                            .message(),
                        ));
                    }
                } else {
                    decl_key = Some(key);
                }
                root_plans.push((root.clone(), Arc::clone(snap), plan));
            }

            let Some((decl_path, decl_fp, decl_start, decl_end)) = decl_key else {
                return Err(QueryError::new(
                    ErrorCode::InvalidParams,
                    RenameRejectReason::TargetFileNotInProject.message(),
                ));
            };

            // Also include any sibling entry root that imports the declaration file so
            // cross-entry callers are renamed AND verified atomically.
            for (idx, (root, snap)) in snap_pairs.iter().enumerate() {
                if participating_indices.contains(&idx) {
                    continue;
                }
                if q.cancel.is_cancelled() || q.config.cancellation.is_cancelled() {
                    return Err(ErrorCode::RequestCanceled.into());
                }
                let Some(dfid) = snap.file_id_for_path(&decl_path) else {
                    continue;
                };
                if snap.source(dfid).is_none_or(|s| s.fingerprint != decl_fp) {
                    return Err(ErrorCode::ContentModified.into());
                }
                let plan = match snap.plan_rename_with_input(
                    view,
                    max_source_bytes,
                    dfid,
                    decl_start,
                    new_name,
                ) {
                    Ok(p) => p,
                    Err(RenameRejectReason::Cancelled) => {
                        return Err(ErrorCode::RequestCanceled.into());
                    }
                    Err(reason) => {
                        return Err(QueryError::new(ErrorCode::InvalidParams, reason.message()));
                    }
                };
                let sel = plan.target.record.location.selection_span;
                if normalize_input_path(&plan.declaration_path) != decl_path
                    || plan.declaration_fingerprint != decl_fp
                    || sel.start != decl_start
                    || sel.end != decl_end
                {
                    return Err(QueryError::new(
                        ErrorCode::InvalidParams,
                        RenameRejectReason::CrossFileAmbiguity(
                            "sibling entry resolves declaration differently".into(),
                        )
                        .message(),
                    ));
                }
                root_plans.push((root.clone(), Arc::clone(snap), plan));
            }

            // Merge & conflict-check edits across all affected roots.
            type EditKey = (PathBuf, usize, usize);
            type EditVal = (String, String, PathBuf, FileId, Arc<SemanticQuerySnapshot>);
            let mut merged_edits: BTreeMap<EditKey, EditVal> = BTreeMap::new();
            for (_, snap, plan) in &root_plans {
                for edit in &plan.edits {
                    let key = (
                        normalize_input_path(&edit.path),
                        edit.span.start,
                        edit.span.end,
                    );
                    if let Some((prev_exp, prev_new, _, _, _)) = merged_edits.get(&key) {
                        if prev_exp != &edit.expected_text || prev_new != &edit.new_text {
                            return Err(QueryError::new(
                                ErrorCode::InvalidParams,
                                RenameRejectReason::CrossFileAmbiguity(
                                    "entries produced conflicting rename edits".into(),
                                )
                                .message(),
                            ));
                        }
                    } else {
                        merged_edits.insert(
                            key,
                            (
                                edit.expected_text.clone(),
                                edit.new_text.clone(),
                                edit.path.clone(),
                                edit.file,
                                Arc::clone(snap),
                            ),
                        );
                    }
                }
            }
            // Check no overlapping spans within any file.
            let mut prev_by_file: BTreeMap<&PathBuf, usize> = BTreeMap::new();
            for (path, start, end) in merged_edits.keys() {
                if let Some(&prev_end) = prev_by_file.get(path)
                    && *start < prev_end
                {
                    return Err(QueryError::new(
                        ErrorCode::InvalidParams,
                        RenameRejectReason::CrossFileAmbiguity(
                            "overlapping edits across entries".into(),
                        )
                        .message(),
                    ));
                }
                prev_by_file.insert(path, *end);
            }

            // Temporary-snapshot re-verification on EVERY affected entry root (fail closed).
            let opts = q.options();
            for (root, snap, plan) in &root_plans {
                match verify_rename_plan(snap, Path::new(root), view, &opts, plan) {
                    Ok(()) => {}
                    Err(RenameRejectReason::Cancelled) => {
                        return Err(ErrorCode::RequestCanceled.into());
                    }
                    Err(reason) => {
                        return Err(QueryError::new(ErrorCode::InvalidParams, reason.message()));
                    }
                }
            }

            // Project merged edits to UTF-16 LSP ranges (covering both `.zil` and `.zilp` files).
            let mut projected = Vec::with_capacity(merged_edits.len());
            for ((_, start, end), (_, new_text, orig_path, fid, snap)) in merged_edits {
                let (display_path, range) =
                    project_path_range(docs, &mut sidecar_docs, &snap, fid, &orig_path, start, end)
                        .ok_or(ErrorCode::ContentModified)?;
                projected.push(ProjectedTextEdit {
                    path: display_path,
                    range,
                    new_text,
                });
            }
            Ok(Some(Hit::Rename(projected)))
        }
        Kind::CodeAction {
            end_offset,
            diagnostics,
            only,
        } => {
            if !crate::protocol::navigation::code_action_kind_allowed("quickfix", only.as_deref())
                && !crate::protocol::navigation::code_action_kind_allowed(
                    "quickfix.assist",
                    only.as_deref(),
                )
                && !crate::protocol::navigation::code_action_kind_allowed(
                    "refactor.rewrite",
                    only.as_deref(),
                )
            {
                return Ok(Some(Hit::CodeActions(Vec::new())));
            }
            let opts = q.options();
            let mut common_actions: Option<Vec<ProjectedCodeAction>> = None;
            for (root, snap) in snap_pairs {
                if q.cancel.is_cancelled() || q.config.cancellation.is_cancelled() {
                    return Err(ErrorCode::RequestCanceled.into());
                }
                let Some(file) = snap.file_id_for_path(Path::new(&q.path)) else {
                    continue;
                };
                if !snap
                    .source(file)
                    .is_some_and(|src| src.path == Path::new(&q.path) && src.display_path == q.path)
                {
                    return Err(ErrorCode::ContentModified.into());
                }
                let remapped_diags: Vec<zil_base::Diagnostic> = diagnostics
                    .iter()
                    .map(|d| {
                        let mut cloned = d.clone();
                        if let Some(s) = cloned.span {
                            cloned.span = Some(Span::new(file, s.start, s.end));
                        }
                        cloned
                    })
                    .collect();
                let range = Span::new(file, q.offset, (*end_offset).max(q.offset));
                let plans = code_actions_for_snapshot(
                    snap,
                    Path::new(root),
                    view,
                    &opts,
                    file,
                    range,
                    &remapped_diags,
                );
                if q.cancel.is_cancelled() || q.config.cancellation.is_cancelled() {
                    return Err(ErrorCode::RequestCanceled.into());
                }
                let mut projected_plans = Vec::new();
                for plan in plans {
                    if matches!(plan.applicability, QuickFixApplicability::ExplainOnly)
                        || plan.edits.is_empty()
                        || !crate::protocol::navigation::code_action_kind_allowed(
                            plan.kind,
                            only.as_deref(),
                        )
                    {
                        continue;
                    }
                    let edits = project_verified_edits(snap, docs, q, &plan.edits)?;
                    projected_plans.push(ProjectedCodeAction {
                        title: plan.title,
                        kind: plan.kind,
                        is_preferred: plan.is_preferred
                            && plan.applicability == QuickFixApplicability::MachineApplicable,
                        applicability: plan.applicability,
                        diagnostic_code: plan.diagnostic_code,
                        edits,
                    });
                }
                match &mut common_actions {
                    None => common_actions = Some(projected_plans),
                    Some(prev) => {
                        prev.retain(|a| projected_plans.contains(a));
                    }
                }
            }
            Ok(Some(Hit::CodeActions(common_actions.unwrap_or_default())))
        }
        _ => Ok(None),
    }
}

const MAX_WORKSPACE_SYMBOLS: usize = 100;

fn evaluate_workspace_symbol_roots(
    snap_pairs: &[(String, Arc<SemanticQuerySnapshot>)],
    docs: &mut DocCache,
    q: &Query,
) -> Answer {
    let Kind::WorkspaceSymbol { query } = &q.kind else {
        return Ok(None);
    };
    let trimmed = query.trim();
    type DedupKey = (SymbolId, PathBuf, usize, usize);
    let mut seen: HashSet<DedupKey> = HashSet::new();
    let mut collected: Vec<(u8, bool, String, String, u32, u32, ProjectedWorkspaceSymbol)> =
        Vec::new();

    for (_, snap) in snap_pairs {
        if q.cancel.is_cancelled() || q.config.cancellation.is_cancelled() {
            return Err(ErrorCode::RequestCanceled.into());
        }
        let matches = snap
            .workspace_symbols(query, MAX_WORKSPACE_SYMBOLS, Some(&q.cancel))
            .map_err(|_| QueryError::from(ErrorCode::RequestCanceled))?;
        for m in matches {
            let Some(src) = snap.source(m.location.file) else {
                continue;
            };
            let sel = m.location.selection_span;
            let key = (
                m.symbol.clone(),
                normalize_input_path(&src.path),
                sel.start,
                sel.end,
            );
            if !seen.insert(key) {
                continue;
            }
            let Some(doc) = cached_document(docs, q, snap, m.location.file) else {
                continue;
            };
            let Some(range) = selection(doc, sel.start..sel.end) else {
                continue;
            };
            let case_mismatch = if trimmed.is_empty() {
                false
            } else if m.rank == 0 {
                m.name != trimmed
            } else if m.rank == 1 {
                !m.name.starts_with(trimmed)
            } else if m.rank == 2 {
                !m.name.contains(trimmed)
            } else {
                true
            };
            let name_lower = m.name.to_ascii_lowercase();
            let path = src.display_path.clone();
            collected.push((
                m.rank,
                case_mismatch,
                name_lower,
                path.clone(),
                range.start.line,
                range.start.character,
                ProjectedWorkspaceSymbol {
                    name: m.name,
                    kind: m.kind,
                    path,
                    range,
                    container: m.container,
                },
            ));
        }
    }

    collected
        .sort_by(|a, b| (a.0, a.1, &a.2, &a.3, a.4, a.5).cmp(&(b.0, b.1, &b.2, &b.3, b.4, b.5)));
    if collected.len() > MAX_WORKSPACE_SYMBOLS {
        collected.truncate(MAX_WORKSPACE_SYMBOLS);
    }
    Ok(Some(Hit::WorkspaceSymbols(
        collected
            .into_iter()
            .map(|(_, _, _, _, _, _, s)| s)
            .collect(),
    )))
}

// Compare only paths observed by both entries. File IDs are local to one snapshot.
fn reconcile_shared_entries(
    entries: &mut BTreeMap<String, PublishedEntry>,
    path: &str,
    sources: &BTreeMap<FileId, SourceIdentity>,
    missing: &BTreeSet<PathBuf>,
) -> bool {
    if entries.is_empty() {
        return false;
    }
    let files: BTreeMap<_, _> = sources.values().map(|s| (&s.path, s.fingerprint)).collect();
    let mut earlier_changed = false;
    entries.retain(|root, entry| {
        let cached = &entry.snapshot;
        let changed = cached.sources.values().any(|s| {
            missing.contains(&s.path) || files.get(&s.path).is_some_and(|fp| *fp != s.fingerprint)
        }) || cached
            .probed_missing_paths
            .iter()
            .any(|p| files.contains_key(p));
        earlier_changed |= changed && root.as_str() < path;
        !changed
    });
    earlier_changed
}

fn snapshots_mutually_consistent(snapshots: &[(String, Arc<SemanticQuerySnapshot>)]) -> bool {
    if snapshots.len() <= 1 {
        return true;
    }
    let mut seen_files: BTreeMap<&Path, Fingerprint> = BTreeMap::new();
    let mut seen_missing: BTreeSet<&Path> = BTreeSet::new();
    for (_, snap) in snapshots {
        for src in snap.sources.values() {
            if seen_missing.contains(src.path.as_path()) {
                return false;
            }
            if let Some(prev) = seen_files.insert(src.path.as_path(), src.fingerprint)
                && prev != src.fingerprint
            {
                return false;
            }
        }
        for missing in &snap.probed_missing_paths {
            if seen_files.contains_key(missing.as_path()) {
                return false;
            }
            seen_missing.insert(missing.as_path());
        }
    }
    true
}

fn emit_query_trace(q: &Query, stats: &Stats, activity: QueryActivity) {
    let during_verify = activity.job_kind == Some(ActiveJobKind::Verify);
    let during_layer1 = during_verify && activity.verify_phase == ActiveVerifyPhase::Layer1Verify;
    eprintln!(
        "{}",
        serde_json::json!({
            "query": format!("{:?}", q.kind),
            "path": super::protocol::client_path(&q.path),
            "revision": q.input.revision(),
            "snapshotRequests": stats.requests,
            "foregroundAdoptions": stats.foreground_adoptions,
            "driverSnapshotRequests": stats.driver_requests,
            "verificationRequests": stats.verify_requests,
            "driverReuses": stats.driver_reuses,
            "publishedSnapshots": stats.published_snapshots,
            "activeJobKind": activity.job_kind.map_or("none", ActiveJobKind::as_str),
            "activeVerifyPhase": activity.verify_phase.as_str(),
            "answeredDuringVerify": during_verify,
            "answeredDuringLayer1Verify": during_layer1,
        })
    );
}

#[derive(Default)]
struct Stats {
    requests: usize,
    foreground_adoptions: usize,
    driver_requests: usize,
    driver_reuses: usize,
    published_snapshots: usize,
    verify_requests: usize,
}

impl SharedSnapshots {
    pub fn advance(&self, revision: u64, config: Arc<CompileOptions>) {
        let old = {
            let mut store = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if store.revision == revision
                && store
                    .config
                    .as_ref()
                    .is_some_and(|c| Arc::ptr_eq(c, &config))
            {
                return;
            }
            store.revision = revision;
            store.config = Some(config);
            std::mem::take(&mut store.entries)
        };
        drop(old);
    }

    pub fn publish(
        &self,
        path: &str,
        revision: u64,
        config: &Arc<CompileOptions>,
        snapshot: Arc<SemanticQuerySnapshot>,
    ) -> bool {
        if snapshot.revision != revision || snapshot.entry != Path::new(path) {
            return false;
        }
        let (published, dropped) = {
            let mut store = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if revision < store.revision {
                return false;
            }
            if revision == store.revision
                && store
                    .config
                    .as_ref()
                    .is_some_and(|c| !Arc::ptr_eq(c, config))
            {
                return false;
            }
            let mut dropped = BTreeMap::new();
            if revision > store.revision || store.config.is_none() {
                dropped = std::mem::take(&mut store.entries);
                store.revision = revision;
                store.config = Some(config.clone());
            }
            if store.entries.get(path).is_some_and(|existing| {
                existing.snapshot.snapshot_fingerprint == snapshot.snapshot_fingerprint
            }) {
                (false, dropped)
            } else {
                reconcile_shared_entries(
                    &mut store.entries,
                    path,
                    &snapshot.sources,
                    &snapshot.probed_missing_paths,
                );
                store.entries.insert(
                    path.to_owned(),
                    PublishedEntry {
                        snapshot,
                        adopted: false,
                    },
                );
                (true, dropped)
            }
        };
        drop(dropped);
        published
    }

    // Verify can observe a disk change before the file watcher advances the revision.
    pub fn reconcile(&self, path: &str, report: &DiagnosticReport) {
        let removed = {
            let mut store = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if store.revision != report.revision {
                return;
            }
            if !report.is_committable() {
                if report.outcome == DiagnosticOutcome::ResourceLimit
                    && store.entries.get(path).is_some_and(|entry| {
                        entry.snapshot.snapshot_fingerprint == report.snapshot_fingerprint
                    })
                {
                    store.entries.remove(path)
                } else {
                    None
                }
            } else if report.report.full_fallback_rebuilds == 0
                && store.entries.get(path).is_some_and(|entry| {
                    entry
                        .snapshot
                        .is_valid_for(report.revision, report.snapshot_fingerprint)
                })
            {
                return;
            } else {
                let old = store.entries.remove(path);
                reconcile_shared_entries(
                    &mut store.entries,
                    path,
                    &report.sources,
                    &report.probed_missing_paths,
                );
                old
            }
        };
        drop(removed);
    }

    /// Checks all published snapshots for `(revision, config)` against `input` and
    /// returns any drifted filesystem paths for `textDocument/didSave`.
    pub fn drifted_disk_paths(
        &self,
        revision: u64,
        config: &Arc<CompileOptions>,
        input: &dyn InputView,
    ) -> Vec<(String, DiskChange)> {
        let snaps: Vec<Arc<SemanticQuerySnapshot>> = {
            let store = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if store.revision != revision
                || !store
                    .config
                    .as_ref()
                    .is_some_and(|c| Arc::ptr_eq(c, config))
            {
                return Vec::new();
            }
            store
                .entries
                .values()
                .map(|entry| Arc::clone(&entry.snapshot))
                .collect()
        };
        let mut drifted: BTreeMap<String, DiskChange> = BTreeMap::new();
        for snap in snaps {
            for (path, exists) in snap.drifted_disk_paths(input) {
                if let Some(key) = path.to_str() {
                    drifted.insert(
                        key.to_owned(),
                        if exists {
                            DiskChange::Present
                        } else {
                            DiskChange::Deleted
                        },
                    );
                }
            }
        }
        drifted.into_iter().collect()
    }

    fn evict_matching(
        &self,
        revision: u64,
        config: &Arc<CompileOptions>,
        evict: &[(String, Arc<SemanticQuerySnapshot>)],
    ) {
        if evict.is_empty() {
            return;
        }
        let mut removed = Vec::with_capacity(evict.len());
        {
            let mut store = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if store.revision != revision
                || !store
                    .config
                    .as_ref()
                    .is_some_and(|c| Arc::ptr_eq(c, config))
            {
                return;
            }
            for (path, snap) in evict {
                if store
                    .entries
                    .get(path)
                    .is_some_and(|entry| Arc::ptr_eq(&entry.snapshot, snap))
                    && let Some(old) = store.entries.remove(path)
                {
                    removed.push(old);
                }
            }
        }
        drop(removed);
    }

    /// Fast lock-only check (zero syscalls / zero disk I/O) reporting whether every
    /// required entry root for `q` is already published for `(q.revision, q.config)`.
    pub fn has_ready_roots(&self, q: &Query) -> bool {
        if q.cancel.is_cancelled() || q.config.cancellation.is_cancelled() {
            return true;
        }
        let roots = required_roots(q);
        let store = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if store.revision != q.input.revision()
            || !store
                .config
                .as_ref()
                .is_some_and(|c| Arc::ptr_eq(c, &q.config))
        {
            return false;
        }
        roots
            .into_iter()
            .flat_map(|r| r.iter())
            .chain(roots.is_none().then_some(&q.path))
            .all(|path| store.entries.contains_key(path))
    }

    /// Attempts to answer `q` using already-published same-revision snapshots without
    /// holding any lock during evaluation. Verifies compiler-observed input freshness
    /// through `view` (which callers wrap in [`MemoizedInputView`] to coalesce shared
    /// dependencies across roots and queued same-revision queries) and checks
    /// cross-entry consistency before answering or adopting any snapshot.
    /// Returns `None` if any required entry root is missing or stale.
    pub fn try_resolve_with_view(
        &self,
        q: &Query,
        view: &dyn InputView,
        docs: &mut DocCache,
        trace: bool,
        activity: QueryActivity,
    ) -> Option<Answer> {
        if q.cancel.is_cancelled() || q.config.cancellation.is_cancelled() {
            return Some(Err(ErrorCode::RequestCanceled.into()));
        }
        let roots = required_roots(q);
        let snapshots: Vec<(String, Arc<SemanticQuerySnapshot>, bool)> = {
            let store = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if store.revision != q.input.revision()
                || !store
                    .config
                    .as_ref()
                    .is_some_and(|c| Arc::ptr_eq(c, &q.config))
            {
                return None;
            }
            let required_present = roots
                .into_iter()
                .flat_map(|r| r.iter())
                .chain(roots.is_none().then_some(&q.path))
                .all(|path| store.entries.contains_key(path));
            if !required_present {
                return None;
            }
            roots
                .into_iter()
                .flat_map(|r| r.iter())
                .chain(roots.is_none().then_some(&q.path))
                .map(|path| {
                    let entry = store.entries.get(path).expect("checked present");
                    (path.clone(), Arc::clone(&entry.snapshot), entry.adopted)
                })
                .collect()
        };

        // Validate compiler-observed input freshness against the deduplicated InputView
        // outside the lock so unobserved disk changes (content, line moves, missing->present,
        // symlink redirects, or dual-dependency drift masked by a transient error) can never
        // be served from stale pre-published or cached snapshots.
        // An already-adopted snapshot retains its held handle across transient disk I/O or
        // resource-limit errors ONLY when all other observed inputs are confirmed unchanged.
        let mut stale: Vec<(String, Arc<SemanticQuerySnapshot>)> = Vec::new();
        for (path, snap, adopted) in &snapshots {
            match snap.check_freshness(view, Some(&q.cancel)) {
                SnapshotFreshness::Fresh => {}
                SnapshotFreshness::Cancelled => {
                    return Some(Err(ErrorCode::RequestCanceled.into()));
                }
                SnapshotFreshness::Drifted => {
                    stale.push((path.clone(), Arc::clone(snap)));
                }
                SnapshotFreshness::IoError | SnapshotFreshness::ResourceLimit => {
                    if !adopted {
                        stale.push((path.clone(), Arc::clone(snap)));
                    }
                }
            }
        }
        if !stale.is_empty() {
            self.evict_matching(q.input.revision(), &q.config, &stale);
            return None;
        }
        let snap_pairs: Vec<(String, Arc<SemanticQuerySnapshot>)> = snapshots
            .into_iter()
            .map(|(path, snap, _)| (path, snap))
            .collect();
        if !snapshots_mutually_consistent(&snap_pairs) {
            self.evict_matching(q.input.revision(), &q.config, &snap_pairs);
            return None;
        }

        let mut stats = Stats::default();
        {
            let mut store = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if store.revision != q.input.revision()
                || !store
                    .config
                    .as_ref()
                    .is_some_and(|c| Arc::ptr_eq(c, &q.config))
            {
                return None;
            }
            stats.published_snapshots = store.entries.len();
            for (path, snap) in &snap_pairs {
                if let Some(entry) = store.entries.get_mut(path)
                    && Arc::ptr_eq(&entry.snapshot, snap)
                    && !entry.adopted
                {
                    entry.adopted = true;
                    stats.foreground_adoptions += 1;
                    stats.requests += 1;
                }
            }
        }

        let result = if is_refactor_query(&q.kind) {
            evaluate_refactor_roots(&snap_pairs, view, docs, q)
        } else if is_workspace_symbol_query(&q.kind) {
            evaluate_workspace_symbol_roots(&snap_pairs, docs, q)
        } else {
            let mut answer = None;
            (|| -> Answer {
                for (_, snapshot) in &snap_pairs {
                    if q.cancel.is_cancelled() || q.config.cancellation.is_cancelled() {
                        return Err(ErrorCode::RequestCanceled.into());
                    }
                    match evaluate_root(snapshot, docs, q)? {
                        RootOutcome::NotInRoot => continue,
                        RootOutcome::Empty => return Ok(None),
                        RootOutcome::Hit(hit) => {
                            if !combine_candidate(&mut answer, hit) {
                                return Ok(None);
                            }
                        }
                    }
                }
                Ok(answer.map(|a| a.hit))
            })()
        };
        if trace {
            emit_query_trace(q, &stats, activity);
        }
        Some(result)
    }
}

#[derive(Default)]
pub struct Lookups {
    shared: Arc<SharedSnapshots>,
    revision: u64,
    config: Option<Arc<CompileOptions>>,
    view: Option<OverlayInputView>,
    documents: DocCache,
}

impl Lookups {
    pub fn with_shared(shared: Arc<SharedSnapshots>) -> Self {
        Self {
            shared,
            ..Self::default()
        }
    }

    pub fn publish(
        &self,
        path: &str,
        revision: u64,
        config: &Arc<CompileOptions>,
        snapshot: Arc<SemanticQuerySnapshot>,
    ) -> bool {
        self.shared.publish(path, revision, config, snapshot)
    }

    // Verify can observe a disk change before the file watcher advances the revision.
    pub fn reconcile(&mut self, path: &str, report: &DiagnosticReport) {
        self.shared.reconcile(path, report);
    }

    pub fn run(&mut self, session: &mut EditorSession, q: &Query, trace: bool) -> Answer {
        let mut stats = Stats::default();
        let answer = self.resolve(session, q, &mut stats);
        if trace {
            emit_query_trace(
                q,
                &stats,
                QueryActivity {
                    job_kind: Some(ActiveJobKind::Navigate),
                    verify_phase: ActiveVerifyPhase::Idle,
                },
            );
        }
        answer
    }

    fn resolve(&mut self, session: &mut EditorSession, q: &Query, stats: &mut Stats) -> Answer {
        if q.input.revision() != self.revision
            || !self
                .config
                .as_ref()
                .is_some_and(|c| Arc::ptr_eq(c, &q.config))
        {
            self.view = None;
            self.documents.clear();
            self.revision = q.input.revision();
            self.config = Some(q.config.clone());
        }
        self.shared.advance(q.input.revision(), q.config.clone());
        // A configured entry owns its own file for point queries; references & rename scan all entries.
        let roots = required_roots(q);
        let paths = roots
            .into_iter()
            .flat_map(|r| r.iter())
            .chain(roots.is_none().then_some(&q.path));
        let mut answer = None;
        let refactor = is_refactor_query(&q.kind);
        let workspace_sym = is_workspace_symbol_query(&q.kind);
        let aggregate = refactor || workspace_sym;
        let mut collected_snaps: Vec<(String, Arc<SemanticQuerySnapshot>)> = Vec::new();
        let base_view = self.view.get_or_insert_with(|| q.input.view()).clone();
        let memo_view = MemoizedInputView::new(&base_view);
        for path in paths {
            if q.cancel.is_cancelled() || q.config.cancellation.is_cancelled() {
                return Err(ErrorCode::RequestCanceled.into());
            }
            let cached_entry = {
                let store = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
                if store.revision != self.revision
                    || !store
                        .config
                        .as_ref()
                        .is_some_and(|c| Arc::ptr_eq(c, &q.config))
                {
                    return Err(ErrorCode::ContentModified.into());
                }
                stats.published_snapshots = store.entries.len();
                store
                    .entries
                    .get(path)
                    .map(|entry| (Arc::clone(&entry.snapshot), entry.adopted))
            };
            let cached = match cached_entry {
                Some((snap, adopted)) => match snap.check_freshness(&memo_view, Some(&q.cancel)) {
                    SnapshotFreshness::Fresh => {
                        if !adopted {
                            let mut store =
                                self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(entry) = store.entries.get_mut(path)
                                && Arc::ptr_eq(&entry.snapshot, &snap)
                                && !entry.adopted
                            {
                                entry.adopted = true;
                                stats.foreground_adoptions += 1;
                                stats.requests += 1;
                            }
                        }
                        Some(snap)
                    }
                    SnapshotFreshness::Cancelled => return Err(ErrorCode::RequestCanceled.into()),
                    SnapshotFreshness::Drifted => {
                        self.shared.evict_matching(
                            self.revision,
                            &q.config,
                            &[(path.clone(), snap)],
                        );
                        None
                    }
                    SnapshotFreshness::IoError | SnapshotFreshness::ResourceLimit => {
                        if adopted {
                            Some(snap)
                        } else {
                            self.shared.evict_matching(
                                self.revision,
                                &q.config,
                                &[(path.clone(), snap)],
                            );
                            None
                        }
                    }
                },
                None => None,
            };
            let snapshot = if let Some(snapshot) = cached {
                snapshot
            } else {
                let options = SemanticQueryOptions::fast(q.options());
                stats.requests += 1;
                stats.driver_requests += 1;
                stats.verify_requests += usize::from(options.verify);
                let result = session.semantic_snapshot(Path::new(path), &memo_view, &options);
                if q.cancel.is_cancelled() || q.config.cancellation.is_cancelled() {
                    return Err(ErrorCode::RequestCanceled.into());
                }
                let snapshot = match result {
                    SemanticQueryOutcome::Ready { snapshot, reused } => {
                        stats.driver_reuses += usize::from(reused);
                        snapshot
                    }
                    SemanticQueryOutcome::Cancelled => {
                        return Err(ErrorCode::RequestCanceled.into());
                    }
                    SemanticQueryOutcome::NonCommittable { outcome, .. }
                        if matches!(q.kind, Kind::Completion(_)) =>
                    {
                        return Err(completion::failure::<()>(outcome).unwrap_err().into());
                    }
                    SemanticQueryOutcome::NonCommittable { .. } => {
                        return Err(ErrorCode::RequestFailed.into());
                    }
                };
                if snapshot.revision != self.revision || snapshot.entry != Path::new(path) {
                    return Err(ErrorCode::ContentModified.into());
                }
                let earlier_changed = {
                    let mut store = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
                    if store.revision != self.revision
                        || !store
                            .config
                            .as_ref()
                            .is_some_and(|c| Arc::ptr_eq(c, &q.config))
                    {
                        return Err(ErrorCode::ContentModified.into());
                    }
                    let earlier = reconcile_shared_entries(
                        &mut store.entries,
                        path,
                        &snapshot.sources,
                        &snapshot.probed_missing_paths,
                    );
                    store.entries.insert(
                        path.clone(),
                        PublishedEntry {
                            snapshot: Arc::clone(&snapshot),
                            adopted: true,
                        },
                    );
                    stats.published_snapshots = store.entries.len();
                    earlier
                };
                // An earlier root in this ordered query may have contributed an obsolete hit.
                if roots.is_some() && earlier_changed {
                    return Err(ErrorCode::ContentModified.into());
                }
                snapshot
            };
            if aggregate {
                collected_snaps.push((path.clone(), snapshot));
            } else {
                match evaluate_root(&snapshot, &mut self.documents, q)? {
                    RootOutcome::NotInRoot => continue,
                    RootOutcome::Empty => return Ok(None),
                    RootOutcome::Hit(hit) => {
                        if !combine_candidate(&mut answer, hit) {
                            return Ok(None);
                        }
                    }
                }
            }
        }
        if aggregate {
            if !snapshots_mutually_consistent(&collected_snaps) {
                self.shared
                    .evict_matching(self.revision, &q.config, &collected_snaps);
                return Err(ErrorCode::ContentModified.into());
            }
            if workspace_sym {
                evaluate_workspace_symbol_roots(&collected_snaps, &mut self.documents, q)
            } else {
                evaluate_refactor_roots(&collected_snaps, &memo_view, &mut self.documents, q)
            }
        } else {
            Ok(answer.map(|a| a.hit))
        }
    }
}

#[cfg(test)]
#[path = "lookup_tests.rs"]
mod tests;
