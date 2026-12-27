//! Single-file push diagnostics. Only the serial event loop owns editor state and stdout.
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

enum Event {
    Navigation(Arc<Query>, Answer),
    SnapshotPublished,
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
            client.caps = init
                .capabilities
                .text_document
                .and_then(|c| c.publish_diagnostics)
                .unwrap_or_default();
            *state = State::Initializing;
            let mut caps = serde_json::json!({
                "positionEncoding": "utf-16",
                "definitionProvider": true,
                "hoverProvider": true,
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
        jobs,
        Arc::new(lookup::SharedSnapshots::default()),
        false,
        send,
    )
}

fn serve_with_snapshots(
    completion: Option<completion::Provider>,
    events: Receiver<Event>,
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
    let mut nav_active: Option<Arc<Query>> = None;
    let mut fg_docs = lookup::DocCache::new();
    loop {
        if state == State::Running {
            let mut idx = 0;
            while idx < pending.len() {
                let Some(q) = pending.get(idx).cloned() else {
                    break;
                };
                if nav_active.as_ref().is_some_and(|a| Arc::ptr_eq(a, &q)) {
                    idx += 1;
                    continue;
                }
                let activity = lookup::QueryActivity {
                    job_kind: client.scheduler.active_kind(),
                    verify_phase: client.scheduler.active_verify_phase(),
                };
                if let Some(answer) = snapshots.try_resolve(&q, &mut fg_docs, trace, activity) {
                    if let Some(r) = pending.finish(&client, &q, answer) {
                        send(r.into())?;
                    }
                } else {
                    idx += 1;
                }
            }
        }
        // Prefer input already received to work becoming eligible at the same instant.
        let wait = if state != State::Running || client.scheduler.active.is_some() {
            None
        } else if pending.front().is_some() {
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
                    } else if let Some(q) = pending.front() {
                        client
                            .scheduler
                            .start_navigate(q.cancel.clone(), q.input.revision());
                        nav_active = Some(q.clone());
                        Work::Navigate(q.clone())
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
            Event::SnapshotPublished => {}
            Event::Input(Message::Request(req))
                if state == State::Running
                    && matches!(
                        req.method.as_str(),
                        "textDocument/definition"
                            | "textDocument/hover"
                            | "textDocument/completion"
                    ) =>
            {
                if let Err(response) = pending.start(&client, req) {
                    send(response.into())?;
                }
            }
            Event::Input(Message::Request(req)) => {
                if req.method == "shutdown" {
                    pending.clear(ErrorCode::RequestCanceled, send)?;
                    fg_docs.clear();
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
                    if let Some(r) = pending.cancel(note) {
                        send(r.into())?;
                    }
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
                    let view = client.scheduler.workspace.project_snapshot().view();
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
                        snapshots.advance(after_rev, after_cfg);
                        fg_docs.clear();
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
                        snapshots.advance(after_rev, after_cfg);
                        fg_docs.clear();
                    }
                }
                _ => {}
            },
            Event::Navigation(query, answer) => {
                client.scheduler.finish_navigate();
                nav_active = None;
                if let Some(r) = pending.finish(&client, &query, answer) {
                    send(r.into())?;
                }
            }
            Event::Done(reply) if state == State::Running => client.finish(*reply, send)?,
            Event::Done(_) | Event::Input(Message::Response(_)) => {}
            Event::End(result) => {
                client.scheduler.cancel();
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
                            let _ = tx.try_send(Event::SnapshotPublished);
                        },
                    ))),
                    Work::Navigate(q) => {
                        let result = lookups.run(&mut session, &q, trace);
                        Event::Navigation(q, result)
                    }
                };
                if tx.send(event).is_err() {
                    return;
                }
            }
        })?;
    let mut stdout = io::stdout().lock();
    serve_with_snapshots(
        Some(completion::compiler_batch),
        events,
        jobs,
        snapshots,
        trace,
        &mut |message| message.write(&mut stdout),
    )
}

#[cfg(test)]
mod tests;
