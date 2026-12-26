use super::protocol::navigation::{Answer, Hit, Kind, Query, completion, selection};
use lsp_server::ErrorCode;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use zil_base::{FileId, Fingerprint};
use zil_driver::{
    CompileOptions, GenericInstantiation, SemanticQueryOptions, SemanticQueryOutcome,
    SemanticQuerySnapshot,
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
    fn document(&mut self, q: &Query, file: FileId) -> Option<&Document> {
        use std::collections::btree_map::Entry::*;
        let doc = match self.documents.entry(file) {
            Occupied(item) => item.into_mut(),
            Vacant(item) => item.insert(q.input.source_document(self.snapshot.source(file)?)?),
        };
        Some(doc)
    }

    fn lookup(&mut self, q: &Query, file: FileId) -> Result<Option<Candidate>, ErrorCode> {
        // Accept offsets only for the exact buffer represented in this snapshot.
        if !self
            .snapshot
            .source(file)
            .is_some_and(|s| s.path == Path::new(&q.path))
            || self.document(q, file).is_none()
        {
            return Ok(None);
        }
        let batch = if let Kind::Completion(trigger) = q.kind {
            let provider = q.completion.ok_or(ErrorCode::MethodNotFound)?;
            let result = provider(&self.snapshot, file, q.offset, trigger, &q.cancel)?;
            if q.cancel.is_cancelled() {
                return Err(ErrorCode::RequestCanceled);
            }
            result
        } else {
            None
        };
        Ok(self.project(q, file, batch))
    }

    fn project(
        &mut self,
        q: &Query,
        file: FileId,
        batch: Option<completion::Batch>,
    ) -> Option<Candidate> {
        let (hit, target, ty, instance) = match q.kind {
            Kind::Completion(_) => {
                let result = completion::project(
                    &self.snapshot,
                    file,
                    self.documents.get(&file)?,
                    q,
                    batch?,
                )?;
                (Hit::Completion(result), None, None, None)
            }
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
}

impl Lookups {
    pub fn run(&mut self, session: &mut EditorSession, q: &Query, trace: bool) -> Answer {
        let mut stats = Stats::default();
        let answer = self.resolve(session, q, &mut stats);
        if trace {
            eprintln!(
                "{}",
                serde_json::json!({
                    "query":format!("{:?}",q.kind),"path":q.path,"revision":q.input.revision(),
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
            self.revision = q.input.revision();
            self.config = Some(q.config.clone());
        }
        // A configured entry owns its own file. Shared dependencies need agreement.
        let roots = q.entries.as_ref().filter(|roots| !roots.contains(&q.path));
        let mut answer = None;
        let mut view = None;
        for path in roots
            .into_iter()
            .flat_map(|r| r.iter())
            .chain(roots.is_none().then_some(&q.path))
        {
            if q.cancel.is_cancelled() || q.config.cancellation.is_cancelled() {
                return Err(ErrorCode::RequestCanceled);
            }
            if !self.entries.contains_key(path) {
                let options = SemanticQueryOptions::fast(CompileOptions {
                    cancellation: q.cancel.clone(),
                    ..(*q.config).clone()
                });
                let input = view.get_or_insert_with(|| q.input.view());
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
                    SemanticQueryOutcome::NonCommittable { .. } => {
                        return Err(ErrorCode::RequestFailed);
                    }
                };
                if snapshot.revision != self.revision || snapshot.entry != Path::new(path) {
                    return Err(ErrorCode::ContentModified);
                }
                self.entries.insert(
                    path.clone(),
                    Entry {
                        snapshot,
                        documents: BTreeMap::new(),
                    },
                );
            }
            let entry = self.entries.get_mut(path).unwrap();
            let Some(file) = entry.snapshot.file_id_for_path(Path::new(&q.path)) else {
                continue;
            };
            let Some(hit) = entry.lookup(q, file)? else {
                return Ok(None);
            };
            if answer.as_ref().is_some_and(|prior| prior != &hit) {
                return Ok(None);
            }
            answer = Some(hit);
        }
        Ok(answer.map(|a| a.hit))
    }
}
