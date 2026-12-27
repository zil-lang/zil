use super::protocol::navigation::{Answer, Hit, Kind, Query, completion, selection};
use lsp_server::ErrorCode;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use zil_base::{FileId, Fingerprint};
use zil_driver::{
    CompileOptions, DiagnosticReport, GenericInstantiation, OverlayInputView, SemanticQueryOptions,
    SemanticQueryOutcome, SemanticQuerySnapshot, SourceIdentity,
};
use zil_ide::{Document, EditorSession};

// Only the compiler worker holds handles. File IDs and line indexes belong to one snapshot.
struct Entry {
    snapshot: Arc<SemanticQuerySnapshot>,
    documents: BTreeMap<FileId, Arc<Document>>,
}

// Equal labels can refer to different declarations under different entry roots.
#[derive(PartialEq)]
struct Candidate {
    hit: Hit,
    declaration: Option<(String, Fingerprint, usize, usize)>,
    ty: Option<String>,
    instance: Option<GenericInstantiation>,
}

impl Entry {
    fn document(&mut self, q: &Query, file: FileId) -> Option<&Arc<Document>> {
        use std::collections::btree_map::Entry::*;
        let doc = match self.documents.entry(file) {
            Occupied(item) => item.into_mut(),
            Vacant(item) => item.insert(q.input.source_document(self.snapshot.source(file)?)?),
        };
        Some(doc)
    }

    fn lookup(&mut self, q: &Query, file: FileId) -> Option<Candidate> {
        let (hit, target, ty, instance) = match q.kind {
            Kind::Completion(_) => return None,
            Kind::Definition => {
                let d = self.snapshot.definition_at(file, q.offset)?;
                if d.origin_span.file != file {
                    return None;
                }
                let span = d.target.selection_span;
                let range = selection(self.document(q, span.file)?, span.start..span.end)?;
                let path = self.snapshot.source(span.file)?.display_path.clone();
                (
                    Hit::Definition { path, range },
                    Some(d.target),
                    None,
                    d.instantiation,
                )
            }
            Kind::Hover => {
                let h = self.snapshot.hover_at(file, q.offset)?;
                if h.span.file != file {
                    return None;
                }
                let range = selection(self.document(q, file)?, h.span.start..h.span.end)?;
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
            let source = self.snapshot.source(span.file)?;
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
}

#[derive(Default)]
struct Stats {
    requests: usize,
    reused: usize,
    verify_requests: usize,
}

#[derive(Default)]
pub struct Lookups {
    revision: u64,
    config: Option<Arc<CompileOptions>>,
    entries: BTreeMap<String, Entry>,
    view: Option<OverlayInputView>,
}

impl Lookups {
    // Verify can observe a disk change before the file watcher advances the revision.
    pub fn reconcile(&mut self, path: &str, report: &DiagnosticReport) {
        if self.revision != report.revision || !report.is_committable() {
            return;
        }
        if self.entries.get(path).is_some_and(|entry| {
            entry
                .snapshot
                .is_valid_for(report.revision, report.snapshot_fingerprint)
        }) {
            return;
        }
        self.entries.remove(path);
        self.reconcile_shared(path, &report.sources, &report.probed_missing_paths);
    }

    // Compare only paths observed by both entries. File IDs are local to one snapshot.
    fn reconcile_shared(
        &mut self,
        path: &str,
        sources: &BTreeMap<FileId, SourceIdentity>,
        missing: &BTreeSet<PathBuf>,
    ) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        let files: BTreeMap<_, _> = sources.values().map(|s| (&s.path, s.fingerprint)).collect();
        let mut earlier_changed = false;
        self.entries.retain(|root, entry| {
            let cached = &entry.snapshot;
            let changed = cached.sources.values().any(|s| {
                missing.contains(&s.path)
                    || files.get(&s.path).is_some_and(|fp| *fp != s.fingerprint)
            }) || cached
                .probed_missing_paths
                .iter()
                .any(|p| files.contains_key(p));
            earlier_changed |= changed && root.as_str() < path;
            !changed
        });
        earlier_changed
    }

    pub fn run(&mut self, session: &mut EditorSession, q: &Query, trace: bool) -> Answer {
        let mut stats = Stats::default();
        let answer = self.resolve(session, q, &mut stats);
        if trace {
            eprintln!(
                "{}",
                serde_json::json!({
                "query":format!("{:?}",q.kind),"path":super::protocol::client_path(&q.path),"revision":q.input.revision(),
                    "snapshotRequests":stats.requests,"verificationRequests":stats.verify_requests,
                    "driverReuses":stats.reused,
                })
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
            self.entries.clear();
            self.view = None;
            self.revision = q.input.revision();
            self.config = Some(q.config.clone());
        }
        // A configured entry owns its own file. Shared dependencies need agreement.
        let roots = q.entries.as_ref().filter(|roots| !roots.contains(&q.path));
        let paths = roots
            .into_iter()
            .flat_map(|r| r.iter())
            .chain(roots.is_none().then_some(&q.path));
        let mut answer = None;
        for path in paths {
            if q.cancel.is_cancelled() || q.config.cancellation.is_cancelled() {
                return Err(ErrorCode::RequestCanceled);
            }
            if !self.entries.contains_key(path) {
                let input = self.view.get_or_insert_with(|| q.input.view());
                let options = SemanticQueryOptions::fast(q.options());
                stats.requests += 1;
                stats.verify_requests += usize::from(options.verify);
                let result = session.semantic_snapshot(Path::new(path), input, &options);
                if q.cancel.is_cancelled() || q.config.cancellation.is_cancelled() {
                    return Err(ErrorCode::RequestCanceled);
                }
                let snapshot = match result {
                    SemanticQueryOutcome::Ready { snapshot, reused } => {
                        stats.reused += usize::from(reused);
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
                let earlier_changed =
                    self.reconcile_shared(path, &snapshot.sources, &snapshot.probed_missing_paths);
                self.entries.insert(
                    path.clone(),
                    Entry {
                        snapshot,
                        documents: BTreeMap::new(),
                    },
                );
                // An earlier root in this ordered query may have contributed an obsolete hit.
                if roots.is_some() && earlier_changed {
                    return Err(ErrorCode::ContentModified);
                }
            }
            let entry = self.entries.get_mut(path).unwrap();
            let Some(file) = entry.snapshot.file_id_for_path(Path::new(&q.path)) else {
                continue;
            };
            // A partial snapshot can answer completion even if the cursor has no navigation hit.
            if !entry
                .snapshot
                .source(file)
                .is_some_and(|src| src.path == Path::new(&q.path) && src.display_path == q.path)
            {
                return Err(ErrorCode::ContentModified);
            }
            let doc = entry.document(q, file).ok_or(ErrorCode::ContentModified)?;
            let candidate = if let Kind::Completion(trigger) = q.kind {
                let doc = doc.clone();
                let projected = completion::project(q, &entry.snapshot, file, &doc, trigger)?;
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
                entry.lookup(q, file)
            };
            let Some(hit) = candidate else {
                return Ok(None);
            };
            if answer.as_ref().is_some_and(|prior| {
                prior != &hit || matches!(&hit.hit, Hit::Completion(p) if p.has_unresolved_origin())
            }) {
                return Ok(None);
            }
            answer = Some(hit);
        }
        Ok(answer.map(|a| a.hit))
    }
}

#[cfg(test)]
#[path = "lookup_tests.rs"]
mod tests;
