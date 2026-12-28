use super::protocol::navigation::{Answer, Hit, Kind, Query, completion, selection};
use super::scheduler::ActiveJobKind;
use lsp_server::ErrorCode;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use zil_base::{FileId, Fingerprint};
use zil_driver::{
    ActiveVerifyPhase, CompileOptions, DiagnosticOutcome, DiagnosticReport, GenericInstantiation,
    InputView, MemoizedInputView, OverlayInputView, SemanticQueryOptions, SemanticQueryOutcome,
    SemanticQuerySnapshot, SnapshotFreshness, SourceIdentity,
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
) -> Option<Candidate> {
    let (hit, target, ty, instance) = match q.kind {
        Kind::Completion(_) => return None,
        Kind::Definition => {
            let d = snapshot.definition_at(file, q.offset)?;
            if d.origin_span.file != file {
                return None;
            }
            let span = d.target.selection_span;
            let range = selection(
                cached_document(docs, q, snapshot, span.file)?,
                span.start..span.end,
            )?;
            let path = snapshot.source(span.file)?.display_path.clone();
            (
                Hit::Definition { path, range },
                Some(d.target),
                None,
                d.instantiation,
            )
        }
        Kind::Hover => {
            let h = snapshot.hover_at(file, q.offset)?;
            if h.span.file != file {
                return None;
            }
            let range = selection(
                cached_document(docs, q, snapshot, file)?,
                h.span.start..h.span.end,
            )?;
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
    };
    let declaration = if let Some(target) = target {
        let span = target.selection_span;
        if target.file != span.file {
            return None;
        }
        let source = snapshot.source(span.file)?;
        Some((
            source.display_path.clone(),
            source.fingerprint,
            span.start,
            span.end,
        ))
    } else {
        None
    };
    Some(Candidate {
        hit,
        declaration,
        ty,
        instance,
    })
}

fn evaluate_root(
    snapshot: &SemanticQuerySnapshot,
    docs: &mut DocCache,
    q: &Query,
) -> Result<RootOutcome, ErrorCode> {
    let Some(file) = snapshot.file_id_for_path(Path::new(&q.path)) else {
        return Ok(RootOutcome::NotInRoot);
    };
    // A partial snapshot can answer completion even if the cursor has no navigation hit.
    if !snapshot
        .source(file)
        .is_some_and(|src| src.path == Path::new(&q.path) && src.display_path == q.path)
    {
        return Err(ErrorCode::ContentModified);
    }
    let doc = cached_document(docs, q, snapshot, file)
        .ok_or(ErrorCode::ContentModified)?
        .clone();
    let candidate = if let Kind::Completion(trigger) = q.kind {
        let projected = completion::project(q, snapshot, file, &doc, trigger)?;
        if q.cancel.is_cancelled() || q.config.cancellation.is_cancelled() {
            return Err(ErrorCode::RequestCanceled);
        }
        projected.map(|result| Candidate {
            hit: Hit::Completion(result),
            declaration: None,
            ty: None,
            instance: None,
        })
    } else {
        lookup_in_snapshot(snapshot, docs, q, file)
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
        let roots = q.entries.as_ref().filter(|roots| !roots.contains(&q.path));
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
            return Some(Err(ErrorCode::RequestCanceled));
        }
        let roots = q.entries.as_ref().filter(|roots| !roots.contains(&q.path));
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
                    return Some(Err(ErrorCode::RequestCanceled));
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

        let mut answer = None;
        let result = (|| -> Answer {
            for (_, snapshot) in &snap_pairs {
                if q.cancel.is_cancelled() || q.config.cancellation.is_cancelled() {
                    return Err(ErrorCode::RequestCanceled);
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
        })();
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
        // A configured entry owns its own file. Shared dependencies need agreement.
        let roots = q.entries.as_ref().filter(|roots| !roots.contains(&q.path));
        let paths = roots
            .into_iter()
            .flat_map(|r| r.iter())
            .chain(roots.is_none().then_some(&q.path));
        let mut answer = None;
        let base_view = self.view.get_or_insert_with(|| q.input.view()).clone();
        let memo_view = MemoizedInputView::new(&base_view);
        for path in paths {
            if q.cancel.is_cancelled() || q.config.cancellation.is_cancelled() {
                return Err(ErrorCode::RequestCanceled);
            }
            let cached_entry = {
                let store = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
                if store.revision != self.revision
                    || !store
                        .config
                        .as_ref()
                        .is_some_and(|c| Arc::ptr_eq(c, &q.config))
                {
                    return Err(ErrorCode::ContentModified);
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
                    SnapshotFreshness::Cancelled => return Err(ErrorCode::RequestCanceled),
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
                    return Err(ErrorCode::RequestCanceled);
                }
                let snapshot = match result {
                    SemanticQueryOutcome::Ready { snapshot, reused } => {
                        stats.driver_reuses += usize::from(reused);
                        snapshot
                    }
                    SemanticQueryOutcome::Cancelled => return Err(ErrorCode::RequestCanceled),
                    SemanticQueryOutcome::NonCommittable { outcome, .. }
                        if matches!(q.kind, Kind::Completion(_)) =>
                    {
                        return completion::failure(outcome);
                    }
                    SemanticQueryOutcome::NonCommittable { .. } => {
                        return Err(ErrorCode::RequestFailed);
                    }
                };
                if snapshot.revision != self.revision || snapshot.entry != Path::new(path) {
                    return Err(ErrorCode::ContentModified);
                }
                let earlier_changed = {
                    let mut store = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
                    if store.revision != self.revision
                        || !store
                            .config
                            .as_ref()
                            .is_some_and(|c| Arc::ptr_eq(c, &q.config))
                    {
                        return Err(ErrorCode::ContentModified);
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
                    return Err(ErrorCode::ContentModified);
                }
                snapshot
            };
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
        Ok(answer.map(|a| a.hit))
    }
}

#[cfg(test)]
#[path = "lookup_tests.rs"]
mod tests;
