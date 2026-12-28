//! On-demand, `#302`-isolated formal verification LSP handler (`zil/prove` & `zil/proveStatus`).
//!
//! Architectural isolation invariants:
//! - When compiled WITHOUT `--features formal`, this module links ZERO `zil-prove` symbols and
//!   cleanly rejects `zil/prove` with a structured unsupported error.
//! - When compiled WITH `--features formal`, the dedicated `zil-formal` worker thread is spawned
//!   **lazily on the first `zil/prove` request only** — ordinary LSP sessions spawn zero proof
//!   threads, allocate zero Layer-2 proof caches, invoke zero solvers, and never scan `.zilp`
//!   sidecars.
//! - Every `zil/prove` request executes through `CompilationSession::prove_input_view` over the
//!   exact captured `ProjectSnapshot` (`OverlayInputView`) and cooperative `CancellationToken`.
//! - Before returning or recording any proof result, the late-reply guard re-checks workspace
//!   revision, configuration, overlay content fingerprint, and every observed `.zil` / `.zilp`
//!   input (including unopened sidecars on disk). Any change marks the reply `Stale` and NEVER
//!   publishes an outdated `Proved` verdict onto a newer snapshot.

use super::Event;
use super::protocol::{Client, SendMessage};
#[cfg(feature = "formal")]
use lsp_server::RequestId;
use lsp_server::{ErrorCode, Notification, Request, Response};
use std::io;
use std::sync::mpsc::SyncSender;

#[cfg(feature = "formal")]
use std::collections::BTreeMap;
#[cfg(feature = "formal")]
use std::path::{Path, PathBuf};
#[cfg(feature = "formal")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(feature = "formal")]
use std::sync::{Arc, mpsc};
#[cfg(feature = "formal")]
use std::thread;
#[cfg(feature = "formal")]
use std::time::Duration;
#[cfg(feature = "formal")]
use zil_base::{Fingerprint, FingerprintBuilder};
#[cfg(feature = "formal")]
use zil_driver::{
    CancellationToken, CompilationSession, CompileOptions, InputView, ProveCliOptions, ProveReport,
    ProveVerdict, SmtSolver, VerificationLevel, parse_proof_policy,
};
#[cfg(feature = "formal")]
use zil_ide::ProjectSnapshot;

#[cfg(feature = "formal")]
pub struct FormalReply {
    request_id: RequestId,
    entry_path: PathBuf,
    snapshot_revision: u64,
    content_fingerprint: Fingerprint,
    config: Arc<CompileOptions>,
    policy_str: String,
    use_policy_verdict: bool,
    report: ProveReport,
}

#[cfg(not(feature = "formal"))]
pub struct FormalReply;

#[cfg(feature = "formal")]
struct FormalJob {
    request_id: RequestId,
    entry_path: PathBuf,
    snapshot: ProjectSnapshot,
    snapshot_revision: u64,
    content_fingerprint: Fingerprint,
    config: Arc<CompileOptions>,
    options: ProveCliOptions,
    policy_str: String,
    use_policy_verdict: bool,
    cancel: CancellationToken,
    trace: bool,
}

#[cfg(feature = "formal")]
struct InflightFormal {
    request_id: RequestId,
    cancel: CancellationToken,
    stale_due_to_edit: bool,
}

#[cfg(feature = "formal")]
struct LastFormalStatus {
    verdict: String,
    snapshot_revision: u64,
    content_fingerprint: Fingerprint,
    entry_path: PathBuf,
    config: Arc<CompileOptions>,
    observed_inputs: BTreeMap<PathBuf, Option<Fingerprint>>,
    stale: bool,
}

#[derive(Default)]
pub struct FormalManager {
    #[cfg(feature = "formal")]
    worker: Option<(
        mpsc::Sender<FormalJob>,
        Arc<AtomicBool>,
        thread::JoinHandle<()>,
    )>,
    #[cfg(feature = "formal")]
    inflight: Vec<InflightFormal>,
    #[cfg(feature = "formal")]
    last_status: Option<LastFormalStatus>,
}

impl FormalManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_formal_method(method: &str) -> bool {
        matches!(method, "zil/prove" | "zil/proveStatus")
    }

    #[cfg(not(feature = "formal"))]
    pub fn handle_request(
        &mut self,
        _client: &Client,
        req: Request,
        _event_tx: Option<&SyncSender<Event>>,
        _trace: bool,
        send: &mut SendMessage,
    ) -> io::Result<()> {
        let resp = match req.method.as_str() {
            "zil/proveStatus" => Response::new_ok(
                req.id,
                serde_json::json!({
                    "featureEnabled": false,
                    "workerSpawned": false,
                    "inflight": false,
                    "lastVerdict": serde_json::Value::Null,
                    "lastSnapshotRevision": serde_json::Value::Null,
                    "stale": false
                }),
            ),
            _ => Response::new_err(
                req.id,
                ErrorCode::MethodNotFound as i32,
                "formal verification feature not enabled in this zil-lsp build".into(),
            ),
        };
        send(resp.into())
    }

    #[cfg(feature = "formal")]
    pub fn handle_request(
        &mut self,
        client: &Client,
        req: Request,
        event_tx: Option<&SyncSender<Event>>,
        trace: bool,
        send: &mut SendMessage,
    ) -> io::Result<()> {
        if req.method == "zil/proveStatus" {
            let status = self.build_status_json(client);
            return send(Response::new_ok(req.id, status).into());
        }

        let Some(tx_ev) = event_tx else {
            return send(
                Response::new_err(
                    req.id,
                    ErrorCode::InternalError as i32,
                    "formal verification worker unavailable in test harness".into(),
                )
                .into(),
            );
        };

        let parsed = match parse_prove_params(&req.params) {
            Ok(p) => p,
            Err(msg) => {
                return send(
                    Response::new_err(req.id, ErrorCode::InvalidParams as i32, msg).into(),
                );
            }
        };

        // Lazily spawn the dedicated `zil-formal` worker ONLY on first `zil/prove` request.
        if self.worker.is_none() {
            let worker = spawn_formal_worker(tx_ev.clone())?;
            self.worker = Some(worker);
        }

        let snapshot = client.scheduler.workspace.project_snapshot();
        let snapshot_revision = snapshot.revision();
        let config = client.scheduler.workspace.configuration();
        let content_fingerprint =
            compute_formal_snapshot_fingerprint(&parsed.entry_path, &snapshot);

        let cancel = CancellationToken::new();
        let mut options = parsed.options;
        options.compile = (*config).clone();
        options.compile.cancellation = cancel.clone();
        options.prove.cancellation = Some(cancel.clone());
        let policy_str = options.prove.effective_policy().as_str().to_owned();
        let use_policy_verdict = options.prove.policy.is_some();

        let job = FormalJob {
            request_id: req.id.clone(),
            entry_path: parsed.entry_path,
            snapshot,
            snapshot_revision,
            content_fingerprint,
            config,
            options,
            policy_str,
            use_policy_verdict,
            cancel: cancel.clone(),
            trace,
        };

        self.inflight.push(InflightFormal {
            request_id: req.id,
            cancel,
            stale_due_to_edit: false,
        });

        let (job_tx, _, _) = self.worker.as_ref().expect("formal worker spawned");
        if job_tx.send(job).is_err() {
            let removed = self.inflight.pop().expect("just pushed");
            return send(
                Response::new_err(
                    removed.request_id,
                    ErrorCode::InternalError as i32,
                    "formal verification worker stopped".into(),
                )
                .into(),
            );
        }
        Ok(())
    }

    #[cfg(not(feature = "formal"))]
    pub fn cancel(&mut self, _note: &Notification) -> Option<Response> {
        None
    }

    #[cfg(feature = "formal")]
    pub fn cancel(&mut self, note: &Notification) -> Option<Response> {
        let id_val = note.params.get("id")?;
        let id: RequestId = serde_json::from_value(id_val.clone()).ok()?;
        let pos = self
            .inflight
            .iter()
            .position(|entry| entry.request_id == id)?;
        let removed = self.inflight.remove(pos);
        removed.cancel.cancel();
        Some(Response::new_err(
            removed.request_id,
            ErrorCode::RequestCanceled as i32,
            "formal proof request canceled".into(),
        ))
    }

    #[cfg(not(feature = "formal"))]
    pub fn on_workspace_changed(&mut self, _client: &Client) {}

    #[cfg(feature = "formal")]
    pub fn on_workspace_changed(&mut self, _client: &Client) {
        for entry in &mut self.inflight {
            entry.stale_due_to_edit = true;
            entry.cancel.cancel();
        }
        if let Some(last) = &mut self.last_status {
            last.stale = true;
            last.verdict = ProveVerdict::Stale.as_str().to_owned();
        }
    }

    #[cfg(not(feature = "formal"))]
    pub fn finish(
        &mut self,
        _client: &Client,
        _reply: FormalReply,
        _send: &mut SendMessage,
    ) -> io::Result<()> {
        Ok(())
    }

    #[cfg(feature = "formal")]
    pub fn finish(
        &mut self,
        client: &Client,
        reply: FormalReply,
        send: &mut SendMessage,
    ) -> io::Result<()> {
        let Some(pos) = self
            .inflight
            .iter()
            .position(|entry| entry.request_id == reply.request_id)
        else {
            // Already explicitly canceled via `$/cancelRequest` or shutdown: discard silently.
            return Ok(());
        };
        let inflight = self.inflight.remove(pos);

        let current_snapshot = client.scheduler.workspace.project_snapshot();
        let current_rev = current_snapshot.revision();
        let current_cfg = client.scheduler.workspace.configuration();

        let stale_reason = detect_staleness(
            inflight.stale_due_to_edit,
            reply.snapshot_revision,
            current_rev,
            &reply.config,
            &current_cfg,
            &reply.entry_path,
            reply.content_fingerprint,
            &reply.report.observed_inputs,
            &current_snapshot,
        );

        if let Some(reason) = stale_reason {
            self.last_status = Some(LastFormalStatus {
                verdict: ProveVerdict::Stale.as_str().to_owned(),
                snapshot_revision: reply.snapshot_revision,
                content_fingerprint: reply.content_fingerprint,
                entry_path: reply.entry_path,
                config: reply.config,
                observed_inputs: reply.report.observed_inputs,
                stale: true,
            });
            let payload = serde_json::json!({
                "verdict": ProveVerdict::Stale.as_str(),
                "stale": true,
                "staleReason": reason,
                "policy": reply.policy_str,
                "snapshotRevision": reply.snapshot_revision,
                "currentRevision": current_rev,
                "obligations": [],
                "failures": [],
                "diagnostics": []
            });
            return send(Response::new_ok(reply.request_id, payload).into());
        }

        let payload = build_prove_response_json(&reply);
        let verdict_str = payload["verdict"].as_str().unwrap_or("Failed").to_owned();
        self.last_status = Some(LastFormalStatus {
            verdict: verdict_str,
            snapshot_revision: reply.snapshot_revision,
            content_fingerprint: reply.content_fingerprint,
            entry_path: reply.entry_path,
            config: reply.config,
            observed_inputs: reply.report.observed_inputs,
            stale: false,
        });
        send(Response::new_ok(reply.request_id, payload).into())
    }

    #[cfg(not(feature = "formal"))]
    pub fn shutdown(&mut self, _send: &mut SendMessage) -> io::Result<()> {
        Ok(())
    }

    #[cfg(feature = "formal")]
    pub fn shutdown(&mut self, send: &mut SendMessage) -> io::Result<()> {
        for entry in self.inflight.drain(..) {
            entry.cancel.cancel();
            send(
                Response::new_err(
                    entry.request_id,
                    ErrorCode::RequestCanceled as i32,
                    "server shutting down".into(),
                )
                .into(),
            )?;
        }
        if let Some((tx, shutdown_flag, handle)) = self.worker.take() {
            shutdown_flag.store(true, Ordering::Release);
            drop(tx);
            let _ = handle.join();
        }
        Ok(())
    }

    #[cfg(feature = "formal")]
    fn build_status_json(&mut self, client: &Client) -> serde_json::Value {
        if let Some(last) = &mut self.last_status
            && !last.stale
        {
            let snap = client.scheduler.workspace.project_snapshot();
            let cfg = client.scheduler.workspace.configuration();
            if detect_staleness(
                false,
                last.snapshot_revision,
                snap.revision(),
                &last.config,
                &cfg,
                &last.entry_path,
                last.content_fingerprint,
                &last.observed_inputs,
                &snap,
            )
            .is_some()
            {
                last.stale = true;
                last.verdict = ProveVerdict::Stale.as_str().to_owned();
            }
        }
        serde_json::json!({
            "featureEnabled": true,
            "workerSpawned": self.worker.is_some(),
            "inflight": !self.inflight.is_empty(),
            "lastVerdict": self.last_status.as_ref().map(|s| s.verdict.as_str()),
            "lastSnapshotRevision": self.last_status.as_ref().map(|s| s.snapshot_revision),
            "stale": self.last_status.as_ref().is_some_and(|s| s.stale),
        })
    }
}

#[cfg(feature = "formal")]
impl Drop for FormalManager {
    fn drop(&mut self) {
        for entry in self.inflight.drain(..) {
            entry.cancel.cancel();
        }
        if let Some((tx, shutdown_flag, handle)) = self.worker.take() {
            shutdown_flag.store(true, Ordering::Release);
            drop(tx);
            let _ = handle.join();
        }
    }
}

#[cfg(feature = "formal")]
struct ParsedProveRequest {
    entry_path: PathBuf,
    options: ProveCliOptions,
}

#[cfg(feature = "formal")]
fn parse_prove_params(params: &serde_json::Value) -> Result<ParsedProveRequest, String> {
    let uri_val = params
        .pointer("/textDocument/uri")
        .or_else(|| params.get("uri"))
        .ok_or_else(|| "missing `textDocument.uri` or `uri` in zil/prove params".to_owned())?;
    let uri: lsp_types::Uri = serde_json::from_value(uri_val.clone())
        .map_err(|e| format!("invalid URI in zil/prove params: {e}"))?;
    let path_str = super::protocol::file_path(&uri)?;

    let mut options = ProveCliOptions::default();
    let mut solver_explicit = false;

    if let Some(strict) = params.get("strict").and_then(serde_json::Value::as_bool)
        && strict
    {
        options.prove.strict = true;
    }

    if let Some(mode) = params.get("mode").and_then(serde_json::Value::as_str) {
        options.prove.level = match mode {
            "runtime" | "L1" => VerificationLevel::Runtime,
            "bounded" | "L2" => VerificationLevel::Bounded,
            "smt" | "L3" => VerificationLevel::Smt,
            "lean" | "L4" => VerificationLevel::Lean,
            other => {
                return Err(format!(
                    "unknown mode `{other}`; expected runtime|bounded|smt|lean"
                ));
            }
        };
    }

    if let Some(policy_str) = params.get("policy").and_then(serde_json::Value::as_str) {
        let Some(policy) = parse_proof_policy(policy_str) else {
            return Err(format!(
                "unknown policy `{policy_str}`; expected auto|bounded|smt|lean|strict-hybrid|strict-lean"
            ));
        };
        options.prove.policy = Some(policy);
    }

    if let Some(steps) = params
        .get("boundedSteps")
        .and_then(serde_json::Value::as_u64)
    {
        if !(1..=256).contains(&steps) {
            return Err("boundedSteps must be in 1..=256".to_owned());
        }
        options.prove.bounded_steps = steps as usize;
        if options.prove.policy.is_none() {
            options.prove.level = VerificationLevel::Bounded;
        }
    }

    if let Some(solver_str) = params.get("solver").and_then(serde_json::Value::as_str) {
        solver_explicit = true;
        options.prove.solver = match solver_str {
            "z3" => SmtSolver::Z3,
            "cvc5" => SmtSolver::Cvc5,
            other => return Err(format!("unknown solver `{other}`; expected z3|cvc5")),
        };
    }

    // Match CLI strict default solver parity (`cvc5` when strict / strict policy and solver unset).
    if options.prove.effective_strict() && !solver_explicit {
        options.prove.solver = SmtSolver::Cvc5;
    }

    Ok(ParsedProveRequest {
        entry_path: PathBuf::from(path_str),
        options,
    })
}

#[cfg(feature = "formal")]
fn spawn_formal_worker(
    event_tx: SyncSender<Event>,
) -> io::Result<(
    mpsc::Sender<FormalJob>,
    Arc<AtomicBool>,
    thread::JoinHandle<()>,
)> {
    let (job_tx, job_rx) = mpsc::channel::<FormalJob>();
    let shutdown = Arc::new(AtomicBool::new(false));
    let worker_shutdown = Arc::clone(&shutdown);
    let handle = thread::Builder::new()
        .name("zil-formal".into())
        .stack_size(8 << 20)
        .spawn(move || {
            let mut session = CompilationSession::with_capacity(32);
            while let Ok(job) = job_rx.recv() {
                if worker_shutdown.load(Ordering::Acquire) {
                    return;
                }
                // Cooperative test delay hook (used only when env var is explicitly set).
                if let Some(delay_ms) = env_delay_ms("ZIL_LSP_FORMAL_TEST_DELAY_MS") {
                    let mut remaining = delay_ms;
                    while remaining > 0
                        && !job.cancel.is_cancelled()
                        && !worker_shutdown.load(Ordering::Acquire)
                    {
                        let step = remaining.min(5);
                        thread::sleep(Duration::from_millis(step));
                        remaining -= step;
                    }
                }
                if worker_shutdown.load(Ordering::Acquire) {
                    return;
                }

                let view = job.snapshot.view();
                let report = session.prove_input_view(&job.entry_path, &view, &job.options);

                // Deterministic late-reply test hook (used only when env var is explicitly set).
                if let Some(late_ms) = env_delay_ms("ZIL_LSP_FORMAL_TEST_LATE_REPLY_MS") {
                    let mut remaining = late_ms;
                    while remaining > 0 && !worker_shutdown.load(Ordering::Acquire) {
                        let step = remaining.min(5);
                        thread::sleep(Duration::from_millis(step));
                        remaining -= step;
                    }
                }
                if worker_shutdown.load(Ordering::Acquire) {
                    return;
                }

                if job.trace {
                    let verdict = report
                        .proved
                        .as_ref()
                        .map(|p| {
                            if job.use_policy_verdict {
                                p.policy_verdict().as_str()
                            } else {
                                p.verdict().as_str()
                            }
                        })
                        .unwrap_or("Error");
                    eprintln!(
                        "{}",
                        serde_json::json!({
                            "event": "zil/prove",
                            "path": super::protocol::client_path(&job.entry_path.to_string_lossy()),
                            "revision": job.snapshot_revision,
                            "policy": job.policy_str,
                            "verdict": verdict,
                            "cancelled": job.cancel.is_cancelled(),
                            "proverCalls": report.prover_calls,
                            "externalSolvers": report.external_solver_invocations,
                        })
                    );
                }

                let reply = FormalReply {
                    request_id: job.request_id,
                    entry_path: job.entry_path,
                    snapshot_revision: job.snapshot_revision,
                    content_fingerprint: job.content_fingerprint,
                    config: job.config,
                    policy_str: job.policy_str,
                    use_policy_verdict: job.use_policy_verdict,
                    report,
                };
                if event_tx.send(Event::FormalDone(Box::new(reply))).is_err() {
                    return;
                }
            }
        })?;
    Ok((job_tx, shutdown, handle))
}

#[cfg(feature = "formal")]
fn env_delay_ms(var: &str) -> Option<u64> {
    std::env::var(var)
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&ms| ms > 0)
}

#[cfg(feature = "formal")]
fn compute_formal_snapshot_fingerprint(
    entry_path: &Path,
    snapshot: &ProjectSnapshot,
) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    b.update(b"zil.lsp.formal.snapshot.v1\0");
    b.update(&snapshot.revision().to_le_bytes());

    let view = snapshot.view();
    let canon_entry = view.canonicalize(entry_path);
    hash_path_from_view(&mut b, &view, &canon_entry);
    let sidecar = view.canonicalize(&canon_entry.with_extension("zilp"));
    hash_path_from_view(&mut b, &view, &sidecar);

    // Hash every open unsaved overlay (both `.zil` and `.zilp` buffers).
    for (path, doc) in snapshot.documents() {
        b.update(b"doc\0");
        b.update(&(path.len() as u64).to_le_bytes());
        b.update(path.as_bytes());
        b.update(&doc.version().to_le_bytes());
        let fp = Fingerprint::of(doc.text().as_bytes());
        b.update(&fp.0);
    }
    b.digest()
}

#[cfg(feature = "formal")]
fn hash_path_from_view(b: &mut FingerprintBuilder, view: &dyn InputView, path: &Path) {
    let s = path.to_string_lossy();
    b.update(&(s.len() as u64).to_le_bytes());
    b.update(s.as_bytes());
    let state = view.file_state(path);
    if state.exists() {
        b.update(&[1]);
        match view.read_file(path, 16 * 1024 * 1024) {
            Ok(src) => {
                b.update(&[1]);
                b.update(&src.fingerprint.0);
            }
            Err(_) => b.update(&[0]),
        }
    } else {
        b.update(&[0]);
    }
}

#[cfg(feature = "formal")]
#[allow(clippy::too_many_arguments)]
fn detect_staleness(
    stale_due_to_edit: bool,
    snapshot_revision: u64,
    current_rev: u64,
    old_cfg: &Arc<CompileOptions>,
    current_cfg: &Arc<CompileOptions>,
    entry_path: &Path,
    old_content_fp: Fingerprint,
    observed_inputs: &BTreeMap<PathBuf, Option<Fingerprint>>,
    current_snapshot: &ProjectSnapshot,
) -> Option<String> {
    if stale_due_to_edit {
        return Some("workspace modified while formal proof was in flight".to_owned());
    }
    if snapshot_revision != current_rev {
        return Some(format!(
            "workspace revision advanced from {snapshot_revision} to {current_rev}"
        ));
    }
    if !Arc::ptr_eq(old_cfg, current_cfg) {
        return Some("workspace compiler configuration changed".to_owned());
    }
    let current_fp = compute_formal_snapshot_fingerprint(entry_path, current_snapshot);
    if current_fp != old_content_fp {
        return Some("entry file, sidecar, or open buffer content fingerprint changed".to_owned());
    }
    let current_view = current_snapshot.view();
    for (path, expected_fp) in observed_inputs {
        let state = current_view.file_state(path);
        match (expected_fp, state.exists()) {
            (None, true) => {
                return Some(format!(
                    "observed input `{}` appeared while proving",
                    path.display()
                ));
            }
            (Some(_), false) => {
                return Some(format!(
                    "observed input `{}` was removed while proving",
                    path.display()
                ));
            }
            (Some(prev_fp), true) => match current_view.read_file(path, 16 * 1024 * 1024) {
                Ok(src) if src.fingerprint == *prev_fp => {}
                _ => {
                    return Some(format!(
                        "observed input `{}` changed on disk or overlay while proving",
                        path.display()
                    ));
                }
            },
            (None, false) => {}
        }
    }
    None
}

#[cfg(feature = "formal")]
fn build_prove_response_json(reply: &FormalReply) -> serde_json::Value {
    let report = &reply.report;
    let sidecars: Vec<String> = report
        .sidecar_files
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();

    if let Some(proved) = &report.proved {
        let verdict = if reply.use_policy_verdict {
            proved.policy_verdict()
        } else {
            proved.verdict()
        };
        let obligations: Vec<serde_json::Value> = proved
            .trust_ledger
            .obligations
            .iter()
            .map(|o| {
                serde_json::json!({
                    "name": o.name,
                    "phase": o.phase,
                    "status": o.status.as_str(),
                    "detail": o.detail,
                    "counterexample": o.counterexample,
                    "usedAssumptions": o.used_assumptions.iter().collect::<Vec<_>>(),
                    "blockId": o.block_id,
                })
            })
            .collect();
        let failures: Vec<serde_json::Value> = proved
            .trust_ledger
            .failures
            .iter()
            .map(|f| {
                serde_json::json!({
                    "obligation": f.obligation,
                    "owner": f.owner,
                    "clause": f.clause,
                    "pathId": f.path_id,
                    "phase": f.phase,
                    "kind": f.kind.as_str(),
                    "reason": f.reason,
                    "counterexample": f.counterexample,
                })
            })
            .collect();
        let m = &proved.metrics;
        let r = &proved.reuse_stats;
        serde_json::json!({
            "verdict": verdict.as_str(),
            "policyVerdict": proved.policy_verdict().as_str(),
            "stale": false,
            "policy": proved.policy.as_str(),
            "level": proved.level.as_str(),
            "strict": proved.strict,
            "snapshotRevision": reply.snapshot_revision,
            "contentFingerprint": reply.content_fingerprint.to_hex(),
            "sidecarFiles": sidecars,
            "obligations": obligations,
            "failures": failures,
            "metrics": {
                "programLoc": m.program_loc,
                "specLoc": m.spec_loc,
                "manualProofLoc": m.manual_proof_loc,
                "autoGeneratedProofLoc": m.auto_generated_proof_loc,
                "generatedVcCount": m.generated_vc_count,
                "unprovedObligations": m.unproved_obligations,
                "trustedAxioms": m.trusted_axioms,
                "proveMs": m.prove_ms,
            },
            "reuse": {
                "vcFreshSolves": r.vc_fresh_solves,
                "vcReplayedAlethe": r.vc_replayed_alethe,
                "vcReplayedSmtTrusted": r.vc_replayed_smt_trusted,
                "vcUncovered": r.vc_uncovered,
                "leanFreshRuns": r.lean_fresh_runs,
                "leanReplayedReceipts": r.lean_replayed_receipts,
                "revokedObligations": r.revoked_obligations,
            },
            "diagnostics": []
        })
    } else {
        let diags: Vec<serde_json::Value> = report
            .diagnostics
            .iter()
            .map(|d| {
                serde_json::json!({
                    "code": d.code,
                    "phase": d.phase.as_str(),
                    "category": d.category.as_str(),
                    "message": d.message,
                })
            })
            .collect();
        let verdict = if report.status == zil_base::ResultCategory::Cancelled {
            ProveVerdict::Cancelled
        } else {
            ProveVerdict::SpecError
        };
        serde_json::json!({
            "verdict": verdict.as_str(),
            "stale": false,
            "policy": reply.policy_str,
            "snapshotRevision": reply.snapshot_revision,
            "contentFingerprint": reply.content_fingerprint.to_hex(),
            "sidecarFiles": sidecars,
            "obligations": [],
            "failures": [],
            "diagnostics": diags,
        })
    }
}
