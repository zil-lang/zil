//! Single-file push diagnostics. Only the serial event loop owns editor state and stdout.
mod formal;
mod lookup;
mod protocol;
mod scheduler;

use lsp_server::{ErrorCode, Message, Request, Response};
use lsp_types::InitializeParams;
use protocol::{
    Client, SendMessage,
    navigation::{Answer, Pending, Query, completion},
};
use scheduler::{Job, Reply};
use std::io;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread;
use zil_ide::EditorSession;

enum Work {
    Check(Job),
    Navigate(Arc<Query>),
}

struct FastWork {
    query: Arc<Query>,
    activity: lookup::QueryActivity,
}

enum Event {
    Navigation(Arc<Query>, Answer),
    FastNavigation(Arc<Query>, Answer),
    FastFallback(Arc<Query>),
    SnapshotPublished,
    #[cfg_attr(not(feature = "formal"), allow(dead_code))]
    FormalDone(Box<formal::FormalReply>),
    Input(Message),
    Done(Box<Reply>),
    End(io::Result<()>),
}

#[derive(PartialEq)]
enum State {
    New,
    Initializing,
    Running,
    Shutdown,
}

fn request(client: &mut Client, state: &mut State, req: Request) -> Response {
    let fail =
        |code: ErrorCode, msg: &str| Response::new_err(req.id.clone(), code as i32, msg.into());
    match (&*state, req.method.as_str()) {
        (State::New, "initialize") => {
            let Ok(init) = serde_json::from_value::<InitializeParams>(req.params) else {
                return fail(ErrorCode::InvalidParams, "invalid initialize parameters");
            };
            if let Err(e) = client.configure(init.initialization_options.as_ref()) {
                return fail(ErrorCode::InvalidParams, &e);
            }
            #[allow(deprecated)]
            let root = match init.workspace_folders.as_deref() {
                Some([folder]) => Some(&folder.uri),
                None | Some([]) => init.root_uri.as_ref(),
                _ => None,
            };
            if let Some(root) = root
                && let Err(e) = client.load_manifest(root)
            {
                client.scheduler.entries = None;
                return fail(ErrorCode::InvalidParams, &e);
            }
            let text_doc = init.capabilities.text_document;
            client.caps = text_doc
                .as_ref()
                .and_then(|c| c.publish_diagnostics.clone())
                .unwrap_or_default();
            client.signature_label_offsets = text_doc
                .as_ref()
                .and_then(|c| c.signature_help.as_ref())
                .and_then(|s| s.signature_information.as_ref())
                .and_then(|si| si.parameter_information.as_ref())
                .and_then(|pi| pi.label_offset_support)
                == Some(true);
            client.flat_document_symbols = text_doc
                .as_ref()
                .and_then(|c| c.document_symbol.as_ref())
                .and_then(|ds| ds.hierarchical_document_symbol_support)
                == Some(false);
            *state = State::Initializing;
            let mut caps = serde_json::json!({
                "positionEncoding": "utf-16",
                "definitionProvider": true,
                "hoverProvider": true,
                "referencesProvider": true,
                "renameProvider": {"prepareProvider": true},
                "codeActionProvider": {"codeActionKinds": ["quickfix"]},
                "signatureHelpProvider": {"triggerCharacters": ["(", ","]},
                "inlayHintProvider": true,
                "documentSymbolProvider": true,
                "workspaceSymbolProvider": true,
                "semanticTokensProvider": {
                    "legend": {
                        "tokenTypes": zil_driver::semantic_query::SEMANTIC_TOKEN_TYPES,
                        "tokenModifiers": zil_driver::semantic_query::SEMANTIC_TOKEN_MODIFIERS,
                    },
                    "full": true,
                    "range": true,
                },
                "textDocumentSync": {"openClose": true, "change": 2, "save": {"includeText": false}}
            });
            if client.completion.is_some() {
                caps["completionProvider"] = serde_json::json!({"triggerCharacters":["."]});
            }
            Response::new_ok(req.id, serde_json::json!({"capabilities":caps}))
        }
        (State::New, _) => fail(ErrorCode::ServerNotInitialized, "initialize required"),
        (State::Shutdown, _) | (_, "initialize") => {
            fail(ErrorCode::InvalidRequest, "invalid lifecycle state")
        }
        (_, "shutdown") => {
            client.scheduler.cancel();
            *state = State::Shutdown;
            Response::new_ok(req.id, ())
        }
        _ => fail(ErrorCode::MethodNotFound, "unsupported request"),
    }
}

#[cfg(test)]
fn serve(
    completion: Option<completion::Provider>,
    events: Receiver<Event>,
    jobs: SyncSender<Work>,
    send: &mut SendMessage,
) -> io::Result<ExitCode> {
    serve_with_snapshots(
        completion,
        events,
        None,
        jobs,
        Arc::new(lookup::SharedSnapshots::default()),
        false,
        send,
    )
}

fn spawn_fast_query_worker(
    snapshots: Arc<lookup::SharedSnapshots>,
    event_tx: SyncSender<Event>,
    trace: bool,
) -> io::Result<(mpsc::Sender<FastWork>, thread::JoinHandle<()>)> {
    let (fast_tx, fast_rx) = mpsc::channel::<FastWork>();
    let handle = thread::Builder::new()
        .name("zil-fast-query".into())
        .stack_size(4 << 20)
        .spawn(move || {
            let mut docs = lookup::DocCache::new();
            let mut last_rev: Option<u64> = None;
            while let Ok(first) = fast_rx.recv() {
                // Coalesce all already-queued fast queries so shared dependencies across
                // roots and same-(revision, config) requests are verified at most once.
                let mut batch = vec![first];
                while let Ok(next) = fast_rx.try_recv() {
                    batch.push(next);
                }
                let mut idx = 0;
                while idx < batch.len() {
                    let rev = batch[idx].query.input.revision();
                    if last_rev != Some(rev) {
                        docs.clear();
                        last_rev = Some(rev);
                    }
                    let cfg = Arc::clone(&batch[idx].query.config);
                    let raw_view = batch[idx].query.input.view();
                    let shared_view = zil_driver::MemoizedInputView::new(&raw_view);
                    while idx < batch.len()
                        && batch[idx].query.input.revision() == rev
                        && Arc::ptr_eq(&batch[idx].query.config, &cfg)
                    {
                        let work = &batch[idx];
                        let ev = match snapshots.try_resolve_with_view(
                            &work.query,
                            &shared_view,
                            &mut docs,
                            trace,
                            work.activity,
                        ) {
                            Some(answer) => Event::FastNavigation(Arc::clone(&work.query), answer),
                            None => Event::FastFallback(Arc::clone(&work.query)),
                        };
                        if event_tx.send(ev).is_err() {
                            return;
                        }
                        idx += 1;
                    }
                }
            }
        })?;
    Ok((fast_tx, handle))
}

fn serve_with_snapshots(
    completion: Option<completion::Provider>,
    events: Receiver<Event>,
    event_tx: Option<SyncSender<Event>>,
    jobs: SyncSender<Work>,
    snapshots: Arc<lookup::SharedSnapshots>,
    trace: bool,
    send: &mut SendMessage,
) -> io::Result<ExitCode> {
    let formal_tx = event_tx.clone();
    let mut fast_worker = match event_tx {
        Some(tx) => Some(spawn_fast_query_worker(Arc::clone(&snapshots), tx, trace)?),
        None => None,
    };
    let result = serve_event_loop(
        completion,
        &events,
        fast_worker.as_ref().map(|(tx, _)| tx),
        formal_tx.as_ref(),
        jobs,
        snapshots,
        trace,
        send,
    );
    // Drop the fast-query sender and the event receiver BEFORE joining the worker so
    // any in-flight `event_tx.send(...)` unblocks immediately and never deadlocks.
    let fast_handle = fast_worker.take().map(|(tx, handle)| {
        drop(tx);
        handle
    });
    drop(events);
    if let Some(handle) = fast_handle {
        let _ = handle.join();
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn serve_event_loop(
    completion: Option<completion::Provider>,
    events: &Receiver<Event>,
    fast_tx: Option<&mpsc::Sender<FastWork>>,
    formal_tx: Option<&SyncSender<Event>>,
    jobs: SyncSender<Work>,
    snapshots: Arc<lookup::SharedSnapshots>,
    trace: bool,
    send: &mut SendMessage,
) -> io::Result<ExitCode> {
    let mut client = Client {
        completion,
        ..Default::default()
    };
    let mut state = State::New;
    let mut pending = Pending::default();
    let mut formal = formal::FormalManager::new();
    let mut nav_active: Option<Arc<Query>> = None;
    let mut fast_inflight: Vec<Arc<Query>> = Vec::new();
    let mut fast_needs_driver: Vec<Arc<Query>> = Vec::new();
    loop {
        if state == State::Running
            && let Some(fast_tx) = fast_tx
        {
            for idx in 0..pending.len() {
                let Some(q) = pending.get(idx).cloned() else {
                    break;
                };
                if nav_active.as_ref().is_some_and(|a| Arc::ptr_eq(a, &q))
                    || fast_inflight.iter().any(|a| Arc::ptr_eq(a, &q))
                    || fast_needs_driver.iter().any(|a| Arc::ptr_eq(a, &q))
                {
                    continue;
                }
                if snapshots.has_ready_roots(&q) {
                    let activity = lookup::QueryActivity {
                        job_kind: client.scheduler.active_kind(),
                        verify_phase: client.scheduler.active_verify_phase(),
                    };
                    fast_inflight.push(Arc::clone(&q));
                    if fast_tx.send(FastWork { query: q, activity }).is_err() {
                        return Err(io::Error::other("fast query worker stopped"));
                    }
                }
            }
        }
        let next_driver_query = (0..pending.len()).find_map(|idx| {
            let q = pending.get(idx)?;
            let in_fast = fast_inflight.iter().any(|a| Arc::ptr_eq(a, q));
            (!in_fast).then(|| Arc::clone(q))
        });
        // Prefer input already received to work becoming eligible at the same instant.
        let wait = if state != State::Running || client.scheduler.active.is_some() {
            None
        } else if next_driver_query.is_some() {
            Some(std::time::Duration::ZERO)
        } else {
            client.scheduler.wait()
        };
        let event = if let Some(delay) = wait {
            match events.recv_timeout(delay) {
                Ok(event) => event,
                Err(RecvTimeoutError::Timeout) => {
                    let work = if let Some(job) = client.scheduler.dispatch() {
                        Work::Check(job)
                    } else if let Some(q) = next_driver_query {
                        client
                            .scheduler
                            .start_navigate(q.cancel.clone(), q.input.revision());
                        nav_active = Some(q.clone());
                        Work::Navigate(q)
                    } else {
                        continue;
                    };
                    jobs.send(work)
                        .map_err(|_| io::Error::other("compiler stopped"))?;
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::other("input stopped"));
                }
            }
        } else {
            events
                .recv()
                .map_err(|_| io::Error::other("input stopped"))?
        };
        match event {
            Event::SnapshotPublished => {
                fast_needs_driver.clear();
            }
            Event::FastNavigation(query, answer) => {
                fast_inflight.retain(|a| !Arc::ptr_eq(a, &query));
                fast_needs_driver.retain(|a| !Arc::ptr_eq(a, &query));
                if let Some(r) = pending.finish(&client, &query, answer) {
                    send(r.into())?;
                }
            }
            Event::FastFallback(query) => {
                fast_inflight.retain(|a| !Arc::ptr_eq(a, &query));
                let still_pending = (0..pending.len())
                    .any(|idx| pending.get(idx).is_some_and(|p| Arc::ptr_eq(p, &query)));
                if still_pending && !fast_needs_driver.iter().any(|a| Arc::ptr_eq(a, &query)) {
                    fast_needs_driver.push(query);
                }
            }
            Event::Input(Message::Request(req))
                if state == State::Running
                    && formal::FormalManager::is_formal_method(&req.method) =>
            {
                formal.handle_request(&client, req, formal_tx, trace, send)?;
            }
            Event::Input(Message::Request(req))
                if state == State::Running
                    && matches!(
                        req.method.as_str(),
                        "textDocument/definition"
                            | "textDocument/hover"
                            | "textDocument/completion"
                            | "textDocument/references"
                            | "textDocument/prepareRename"
                            | "textDocument/rename"
                            | "textDocument/codeAction"
                            | "textDocument/signatureHelp"
                            | "textDocument/inlayHint"
                            | "textDocument/documentSymbol"
                            | "workspace/symbol"
                            | "textDocument/semanticTokens/full"
                            | "textDocument/semanticTokens/range"
                    ) =>
            {
                if let Err(response) = pending.start(&client, req) {
                    send(response.into())?;
                }
            }
            Event::Input(Message::Request(req)) => {
                if req.method == "shutdown" {
                    pending.clear(ErrorCode::RequestCanceled, send)?;
                    formal.shutdown(send)?;
                    fast_needs_driver.clear();
                }
                let resp = request(&mut client, &mut state, req);
                snapshots.advance(
                    client.scheduler.workspace.revision(),
                    client.scheduler.workspace.configuration(),
                );
                send(resp.into())?;
            }
            Event::Input(Message::Notification(note)) => match note.method.as_str() {
                "exit" => {
                    client.scheduler.cancel();
                    let _ = formal.shutdown(send);
                    return Ok(if state == State::Shutdown {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::FAILURE
                    });
                }
                "initialized" if state == State::Initializing => {
                    state = State::Running;
                    let message = if client.scheduler.entries.is_some() {
                        "ZIL checks configured project entries with unsaved buffers."
                    } else {
                        "ZIL checks one standalone buffer. With multiple open documents only local syntax diagnostics are available."
                    };
                    protocol::log(send, message)?;
                }
                "$/cancelRequest" if state == State::Running => {
                    if let Some(r) = formal.cancel(&note) {
                        send(r.into())?;
                    } else if let Some(r) = pending.cancel(note) {
                        send(r.into())?;
                    }
                    fast_needs_driver.retain(|q| !q.cancel.is_cancelled());
                }
                "workspace/didChangeConfiguration" if state == State::Running => {
                    client.apply_inlay_hint_config(note.params.get("settings"));
                }
                "textDocument/didSave" if state == State::Running => {
                    let saved = match protocol::saved_path(&note) {
                        Ok(p) => p,
                        Err(message) => {
                            protocol::log(send, &format!("ZIL ignored save: {message}"))?;
                            continue;
                        }
                    };
                    let rev = client.scheduler.workspace.revision();
                    let cfg = client.scheduler.workspace.configuration();
                    let raw_view = client.scheduler.workspace.project_snapshot().view();
                    let view = zil_driver::MemoizedInputView::new(&raw_view);
                    let mut drifted: std::collections::BTreeMap<String, zil_ide::DiskChange> =
                        snapshots
                            .drifted_disk_paths(rev, &cfg, &view)
                            .into_iter()
                            .collect();
                    for (path, change) in client.scheduler.workspace.detect_disk_drift() {
                        drifted.entry(path).or_insert(change);
                    }
                    let drifted_list: Vec<_> = drifted.into_iter().collect();
                    let action = if !drifted_list.is_empty() {
                        client.scheduler.watched_immediate(&drifted_list);
                        client.publish(send)?;
                        let after_rev = client.scheduler.workspace.revision();
                        let after_cfg = client.scheduler.workspace.configuration();
                        pending.clear(ErrorCode::ContentModified, send)?;
                        formal.on_workspace_changed(&client);
                        fast_needs_driver.clear();
                        snapshots.advance(after_rev, after_cfg);
                        "reverify_disk_drift"
                    } else if client.scheduler.active_verify_revision() == Some(rev) {
                        client.scheduler.expedite_verify();
                        "reused_inflight"
                    } else if client.scheduler.has_pending_verify() {
                        client.scheduler.expedite_verify();
                        "expedited_verify"
                    } else if client.scheduler.is_revision_verified(rev) {
                        "reused_verified"
                    } else {
                        client.scheduler.reverify_now();
                        "reverify_unverified"
                    };
                    if trace {
                        eprintln!(
                            "{}",
                            serde_json::json!({
                                "event": "didSave",
                                "path": protocol::client_path(&saved),
                                "revision": rev,
                                "afterRevision": client.scheduler.workspace.revision(),
                                "action": action,
                                "driftedPaths": drifted_list.len(),
                            })
                        );
                    }
                }
                _ if state == State::Running => {
                    let before_rev = client.scheduler.workspace.revision();
                    let before_cfg = client.scheduler.workspace.configuration();
                    client.notify(note, send)?;
                    let after_rev = client.scheduler.workspace.revision();
                    let after_cfg = client.scheduler.workspace.configuration();
                    if before_rev != after_rev || !Arc::ptr_eq(&before_cfg, &after_cfg) {
                        pending.clear(ErrorCode::ContentModified, send)?;
                        formal.on_workspace_changed(&client);
                        fast_needs_driver.clear();
                        snapshots.advance(after_rev, after_cfg);
                    }
                }
                _ => {}
            },
            Event::Navigation(query, answer) => {
                client.scheduler.finish_navigate();
                nav_active = None;
                fast_needs_driver.retain(|a| !Arc::ptr_eq(a, &query));
                if let Some(r) = pending.finish(&client, &query, answer) {
                    send(r.into())?;
                }
            }
            Event::FormalDone(reply) if state == State::Running => {
                formal.finish(&client, *reply, send)?;
            }
            Event::FormalDone(_) => {}
            Event::Done(reply) if state == State::Running => client.finish(*reply, send)?,
            Event::Done(_) | Event::Input(Message::Response(_)) => {}
            Event::End(result) => {
                client.scheduler.cancel();
                let _ = formal.shutdown(send);
                result?;
                return Ok(ExitCode::FAILURE);
            }
        }
    }
}

fn main() -> io::Result<ExitCode> {
    let (tx, events) = mpsc::sync_channel(32);
    let (jobs, work) = mpsc::sync_channel::<Work>(1);
    let trace = std::env::var_os("ZIL_LSP_TRACE").is_some();
    let snapshots = Arc::new(lookup::SharedSnapshots::default());
    let input = tx.clone();
    thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        loop {
            let result = match Message::read(&mut stdin) {
                Ok(Some(msg)) => {
                    if input.send(Event::Input(msg)).is_err() {
                        return;
                    }
                    continue;
                }
                Ok(None) => Ok(()),
                Err(e) => Err(e),
            };
            let _ = input.send(Event::End(result));
            return;
        }
    });
    let worker_snapshots = Arc::clone(&snapshots);
    let worker_tx = tx.clone();
    thread::Builder::new()
        .name("zil-compiler".into())
        .stack_size(8 << 20)
        .spawn(move || {
            let mut session = EditorSession::new();
            let mut lookups = lookup::Lookups::with_shared(worker_snapshots);
            for job in work {
                let event = match job {
                    Work::Check(job) => Event::Done(Box::new(job.run_with_notify(
                        &mut session,
                        &mut lookups,
                        trace,
                        &mut || {
                            let _ = worker_tx.try_send(Event::SnapshotPublished);
                        },
                    ))),
                    Work::Navigate(q) => {
                        let result = lookups.run(&mut session, &q, trace);
                        Event::Navigation(q, result)
                    }
                };
                if worker_tx.send(event).is_err() {
                    return;
                }
            }
        })?;
    let mut stdout = io::stdout().lock();
    serve_with_snapshots(
        Some(completion::compiler_batch),
        events,
        Some(tx),
        jobs,
        snapshots,
        trace,
        &mut |message| message.write(&mut stdout),
    )
}

#[cfg(test)]
mod tests;
