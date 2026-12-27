use super::lookup::Lookups;
use lsp_types::Uri;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound::{Excluded, Unbounded};
use std::sync::Arc;
use std::time::{Duration, Instant};
use zil_base::ResultCategory;
use zil_driver::CancellationToken;
use zil_ide::{
    CheckKind::{self, Parse, Verify},
    CheckRequest, CheckResponse, DiskChange, EditorSession, Outcome, Workspace,
};

const QUIET: Duration = Duration::from_millis(100);

pub struct Buffer {
    pub uri: Uri,
    parse: Option<Instant>,
    parsed: bool,
}

#[derive(Default)]
pub struct Scheduler {
    pub workspace: Workspace,
    pub buffers: BTreeMap<String, Buffer>,
    pub entries: Option<Arc<BTreeSet<String>>>,
    verify_at: Option<Instant>,
    last_entry: Option<String>,
    pub(super) active: Option<CancellationToken>,
}

pub struct Job {
    pub path: String,
    pub kind: CheckKind,
    ready: Instant,
    version: Option<i32>,
    request: CheckRequest,
}

pub struct Reply {
    path: String,
    kind: CheckKind,
    pub response: CheckResponse,
    pub trace: Option<serde_json::Value>,
}

impl Job {
    #[cfg(test)]
    pub fn revision(&self) -> u64 {
        self.request.revision()
    }

    #[cfg(test)]
    pub fn run(self, session: &mut EditorSession, lookups: &mut Lookups, trace: bool) -> Reply {
        self.run_with_notify(session, lookups, trace, &mut || {})
    }

    pub fn run_with_notify(
        self,
        session: &mut EditorSession,
        lookups: &mut Lookups,
        trace: bool,
        on_published: &mut dyn FnMut(),
    ) -> Reply {
        let start = Instant::now();
        let token = self.request.cancellation();
        let revision = self.request.revision();
        let config = self.request.config();
        let path = self.path.clone();
        let mut snapshot_published_us: Option<u128> = None;
        let response = self
            .request
            .run_with_snapshot_hook(session, &mut |snapshot| {
                if !token.is_cancelled() && lookups.publish(&path, revision, &config, snapshot) {
                    if snapshot_published_us.is_none() {
                        snapshot_published_us = Some(start.elapsed().as_micros());
                    }
                    on_published();
                }
            });
        if !token.is_cancelled()
            && let Some(report) = response.report().project()
        {
            lookups.reconcile(&self.path, report);
        }
        let trace = trace.then(|| {
            let report = response.report().compiler();
            serde_json::json!({
                "path": super::protocol::client_path(&self.path),
                "revision": revision,
                "kind": match self.kind { Parse => "parse", Verify => "verify" },
                "version": self.version,
                "queueUs": start.duration_since(self.ready).as_micros(),
                "runUs": start.elapsed().as_micros(),
                "snapshotPublishedUs": snapshot_published_us,
                "status": report.status.as_str(),
                "cancelled": token.is_cancelled(),
                "verificationAttempts": report.verification_attempts,
                "verificationRuns": report.verification_runs,
                "proverCalls": report.prover_calls,
                "externalSolvers": report.external_solver_invocations,
            })
        });
        Reply {
            path: self.path,
            kind: self.kind,
            response,
            trace,
        }
    }
}

impl Scheduler {
    // Keep only readiness here. Snapshot and assign a sequence only at dispatch.
    pub fn edited(&mut self, path: String, uri: Uri) {
        self.buffers.insert(
            path,
            Buffer {
                uri,
                parse: Some(Instant::now()),
                parsed: false,
            },
        );
        self.arm();
    }

    pub fn closed(&mut self, path: &str) {
        self.buffers.remove(path);
        self.arm();
    }

    fn arm(&mut self) {
        self.last_entry = None;
        self.verify_at = Some(Instant::now() + QUIET);
    }

    pub fn watched(&mut self, changes: &[(String, DiskChange)]) {
        if !changes.is_empty() {
            self.workspace.files_changed(changes);
            self.arm();
        }
    }

    fn pending_verify(&self) -> Option<(&str, CheckKind, Instant)> {
        let deadline = self.verify_at?;
        if self.buffers.is_empty() {
            return None;
        }
        // One ordered pass per revision, without creating buffers for disk entries.
        let path = if let Some(entries) = &self.entries {
            let start = self.last_entry.as_ref().map_or(Unbounded, Excluded);
            entries
                .range::<String, _>((start, Unbounded))
                .find(|path| self.buffers.get(*path).is_none_or(|b| b.parsed))?
        } else {
            let (path, buf) = self.buffers.first_key_value()?;
            (self.buffers.len() == 1 && buf.parsed && self.last_entry.is_none()).then_some(path)?
        };
        Some((path, Verify, deadline))
    }

    fn next(&self) -> Option<(&str, CheckKind, Instant)> {
        if self.active.is_some() {
            return None;
        }
        self.buffers
            .iter()
            .filter_map(|(path, buf)| Some((path.as_str(), Parse, buf.parse?)))
            .min_by_key(|job| job.2)
            .or_else(|| self.pending_verify())
    }

    pub fn wait(&self) -> Option<Duration> {
        self.next()
            .map(|(_, _, at)| at.saturating_duration_since(Instant::now()))
    }

    pub fn dispatch(&mut self) -> Option<Job> {
        let (path, kind, ready) = self.next()?;
        if ready > Instant::now() {
            return None;
        }
        let path = path.to_owned();
        let request = if kind == Verify && self.entries.is_some() {
            self.workspace.request_project(&path)
        } else {
            self.workspace.request(&path, kind)
        }
        .expect("project entry or open document");
        let version = self.workspace.snapshot(&path).ok().map(|doc| doc.version());
        match kind {
            Parse => self.buffers.get_mut(&path).unwrap().parse = None,
            Verify => self.last_entry = Some(path.clone()),
        }
        self.active = Some(request.cancellation());
        Some(Job {
            path,
            kind,
            ready,
            request,
            version,
        })
    }

    pub fn finish(&mut self, reply: &Reply) -> Outcome {
        self.active = None;
        let outcome = self.workspace.finish(&reply.response);
        if reply.kind == Parse && matches!(outcome, Outcome::Complete | Outcome::Partial) {
            self.buffers.get_mut(&reply.path).unwrap().parsed =
                reply.response.report().compiler().status == ResultCategory::Success;
        }
        outcome
    }

    pub fn cancel(&self) {
        if let Some(token) = &self.active {
            token.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_entries_are_due_once_per_revision_while_buffers_are_open() {
        let mut s = Scheduler {
            entries: Some(Arc::new(BTreeSet::from(["a".into(), "b".into()]))),
            ..Scheduler::default()
        };
        let mut session = EditorSession::new();
        let mut lookups = Lookups::default();
        for name in ["a", "b", "model"] {
            s.workspace.open(name, 1, "fn f() -> i32 { 1 }").unwrap();
            s.edited(name.into(), format!("file:///{name}").parse().unwrap());
            let parse = s.dispatch().unwrap();
            assert_eq!(parse.kind, Parse);
            s.finish(&parse.run(&mut session, &mut lookups, false));
        }
        for _ in 0..2 {
            s.verify_at = Some(Instant::now());
            for entry in ["a", "b"] {
                let job = s.dispatch().unwrap();
                assert_eq!((job.path.as_str(), job.kind), (entry, Verify));
                assert_eq!(
                    job.request.project().unwrap().revision(),
                    s.workspace.revision()
                );
                let reply = job.run(&mut session, &mut lookups, false);
                assert!(reply.response.report().project().is_some());
                assert_eq!(s.finish(&reply), Outcome::Complete);
            }
            assert!(s.pending_verify().is_none());
            s.watched(&[("model".into(), DiskChange::Present)]);
            assert!(s.buffers.values().all(|b| b.parse.is_none()));
        }
        s.workspace.close("a").unwrap();
        s.closed("a");
        s.verify_at = Some(Instant::now());
        let disk = s.dispatch().unwrap();
        assert_eq!(disk.path, "a");
        assert_eq!(disk.version, None);
        assert!(disk.request.project().is_some());
        s.workspace.open("a", 1, "fn f() -> i32 { 2 }").unwrap();
        s.edited("a".into(), "file:///a".parse().unwrap());
        assert!(disk.request.cancellation().is_cancelled());
        assert_eq!(
            s.finish(&disk.run(&mut session, &mut lookups, false)),
            Outcome::Stale
        );
        for name in ["a", "b", "model"] {
            s.workspace.close(name).unwrap();
            s.closed(name);
        }
        s.watched(&[("model".into(), DiskChange::Present)]);
        assert!(s.next().is_none());
    }
}
