use super::lookup::Lookups;
use lsp_types::Uri;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound::{Excluded, Unbounded};
use std::sync::Arc;
use std::time::{Duration, Instant};
use zil_base::ResultCategory;
use zil_driver::{ActiveVerifyPhase, CancellationToken, VerifyPhaseTracker};
use zil_ide::{
    CheckKind::{self, Parse, Verify},
    CheckRequest, CheckResponse, DiskChange, EditorSession, Outcome, Workspace,
};

const QUIET: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveJobKind {
    Parse,
    Verify,
    Navigate,
}

impl ActiveJobKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Parse => "parse",
            Self::Verify => "verify",
            Self::Navigate => "navigate",
        }
    }
}

pub struct ActiveJob {
    pub token: CancellationToken,
    pub kind: ActiveJobKind,
    pub revision: u64,
    pub phase: Option<VerifyPhaseTracker>,
}

pub struct Buffer {
    pub uri: Uri,
    parse: Option<Instant>,
    parsed: bool,
}

#[derive(Default)]
pub struct Scheduler {
    pub workspace: Workspace,
    pub buffers: BTreeMap<String, Buffer>,
    pub sidecar_uris: BTreeMap<String, Uri>,
    pub entries: Option<Arc<BTreeSet<String>>>,
    verify_at: Option<Instant>,
    last_entry: Option<String>,
    verified_revision: Option<u64>,
    verify_had_failure: bool,
    pub(super) active: Option<ActiveJob>,
}

pub struct Job {
    pub path: String,
    pub kind: CheckKind,
    ready: Instant,
    version: Option<i32>,
    request: CheckRequest,
    phase: Option<VerifyPhaseTracker>,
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
        let response = self.request.run_with_snapshot_and_phase_hook(
            session,
            &mut |snapshot| {
                if !token.is_cancelled() && lookups.publish(&path, revision, &config, snapshot) {
                    if snapshot_published_us.is_none() {
                        snapshot_published_us = Some(start.elapsed().as_micros());
                    }
                    on_published();
                }
            },
            self.phase,
        );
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
        self.verified_revision = None;
        self.verify_had_failure = false;
        self.verify_at = Some(Instant::now() + QUIET);
    }

    pub fn watched(&mut self, changes: &[(String, DiskChange)]) {
        if !changes.is_empty() {
            self.workspace.files_changed(changes);
            self.arm();
        }
    }

    pub fn watched_immediate(&mut self, changes: &[(String, DiskChange)]) {
        if !changes.is_empty() {
            self.workspace.files_changed(changes);
            self.last_entry = None;
            self.verified_revision = None;
            self.verify_had_failure = false;
            self.verify_at = Some(Instant::now());
        }
    }

    pub fn expedite_verify(&mut self) {
        if self.verify_at.is_some() {
            self.verify_at = Some(Instant::now());
        }
    }

    pub fn reverify_now(&mut self) {
        self.last_entry = None;
        self.verified_revision = None;
        self.verify_had_failure = false;
        self.verify_at = Some(Instant::now());
    }

    pub fn active_kind(&self) -> Option<ActiveJobKind> {
        self.active.as_ref().map(|a| a.kind)
    }

    pub fn active_verify_phase(&self) -> ActiveVerifyPhase {
        self.active
            .as_ref()
            .filter(|a| a.kind == ActiveJobKind::Verify)
            .and_then(|a| a.phase.as_ref())
            .map_or(ActiveVerifyPhase::Idle, VerifyPhaseTracker::current)
    }

    pub fn active_verify_revision(&self) -> Option<u64> {
        self.active
            .as_ref()
            .filter(|a| a.kind == ActiveJobKind::Verify)
            .map(|a| a.revision)
    }

    pub fn is_revision_verified(&self, revision: u64) -> bool {
        self.verified_revision == Some(revision) && !self.verify_had_failure
    }

    pub fn has_pending_verify(&self) -> bool {
        self.pending_verify().is_some()
    }

    pub fn start_navigate(&mut self, token: CancellationToken, revision: u64) {
        self.active = Some(ActiveJob {
            token,
            kind: ActiveJobKind::Navigate,
            revision,
            phase: None,
        });
    }

    pub fn finish_navigate(&mut self) {
        self.active = None;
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
        let phase = (kind == Verify).then(VerifyPhaseTracker::new);
        self.active = Some(ActiveJob {
            token: request.cancellation(),
            kind: match kind {
                Parse => ActiveJobKind::Parse,
                Verify => ActiveJobKind::Verify,
            },
            revision: request.revision(),
            phase: phase.clone(),
        });
        Some(Job {
            path,
            kind,
            ready,
            request,
            version,
            phase,
        })
    }

    pub fn finish(&mut self, reply: &Reply) -> Outcome {
        let finished_rev = self.active.as_ref().map(|a| a.revision);
        self.active = None;
        let outcome = self.workspace.finish(&reply.response);
        if reply.kind == Parse && matches!(outcome, Outcome::Complete | Outcome::Partial) {
            self.buffers.get_mut(&reply.path).unwrap().parsed =
                reply.response.report().compiler().status == ResultCategory::Success;
        }
        if reply.kind == Verify {
            let cur_rev = self.workspace.revision();
            if finished_rev == Some(cur_rev) {
                match outcome {
                    Outcome::Complete | Outcome::Partial => {
                        if self.pending_verify().is_none() && !self.verify_had_failure {
                            self.verified_revision = Some(cur_rev);
                        }
                    }
                    Outcome::Failed(_) | Outcome::Cancelled => {
                        self.verify_had_failure = true;
                        self.verified_revision = None;
                    }
                    Outcome::Stale => {}
                }
            }
        }
        outcome
    }

    pub fn cancel(&self) {
        if let Some(active) = &self.active {
            active.token.cancel();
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
