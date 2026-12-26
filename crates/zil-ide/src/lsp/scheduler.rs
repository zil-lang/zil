use lsp_types::Uri;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use zil_base::ResultCategory;
use zil_driver::CancellationToken;
use zil_ide::{
    CheckKind::{self, Parse, Verify},
    CheckRequest, CheckResponse, EditorSession, Outcome, Workspace,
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
    verify_at: Option<Instant>,
    active: Option<CancellationToken>,
}

pub struct Job {
    pub path: String,
    pub kind: CheckKind,
    ready: Instant,
    version: i32,
    request: CheckRequest,
}

pub struct Reply {
    path: String,
    kind: CheckKind,
    pub response: CheckResponse,
}

impl Job {
    pub fn run(self, session: &mut EditorSession, trace: bool) -> Reply {
        let start = Instant::now();
        let token = trace.then(|| self.request.cancellation());
        let response = self.request.run(session);
        if let Some(token) = token {
            let report = response.report().compiler();
            eprintln!(
                "{}",
                serde_json::json!({
                    "kind": match self.kind { Parse => "parse", Verify => "verify" },
                    "version": self.version,
                    "queueUs": start.duration_since(self.ready).as_micros(),
                    "runUs": start.elapsed().as_micros(),
                    "status": report.status.as_str(),
                    "cancelled": token.is_cancelled(),
                    "verificationRuns": report.verification_runs,
                    "proverCalls": report.prover_calls,
                    "externalSolvers": report.external_solver_invocations,
                })
            );
        }
        Reply {
            path: self.path,
            kind: self.kind,
            response,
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
        // The driver cannot certify an overlay of multiple open sources yet.
        self.verify_at = (self.buffers.len() == 1).then(|| Instant::now() + QUIET);
    }

    fn next(&self) -> Option<(&str, CheckKind, Instant)> {
        if self.active.is_some() {
            return None;
        }
        self.buffers
            .iter()
            .filter_map(|(path, buf)| Some((path.as_str(), Parse, buf.parse?)))
            .min_by_key(|job| job.2)
            .or_else(|| {
                let deadline = self.verify_at?;
                let (path, buf) = self.buffers.first_key_value()?;
                buf.parsed.then_some((path.as_str(), Verify, deadline))
            })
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
        let request = self.workspace.request(&path, kind).expect("open document");
        let version = self.workspace.snapshot(&path).unwrap().version();
        match kind {
            Parse => self.buffers.get_mut(&path).unwrap().parse = None,
            Verify => self.verify_at = None,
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
