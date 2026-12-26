//! Single-file push diagnostics. Only the serial event loop owns editor state and stdout.
mod protocol;
mod scheduler;

use lsp_server::{ErrorCode, Message, Request, Response};
use lsp_types::InitializeParams;
use protocol::{Client, SendMessage};
use scheduler::{Job, Reply};
use std::io;
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread;
use zil_ide::EditorSession;

enum Event {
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
            Response::new_ok(
                req.id,
                serde_json::json!({
                    "capabilities": {
                        "positionEncoding": "utf-16",
                        "textDocumentSync": {"openClose": true, "change": 2}
                    }
                }),
            )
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

fn serve(
    events: Receiver<Event>,
    jobs: SyncSender<Job>,
    send: &mut SendMessage,
) -> io::Result<ExitCode> {
    let mut client = Client::default();
    let mut state = State::New;
    loop {
        // Prefer input already received to work becoming eligible at the same instant.
        let wait = if state == State::Running {
            client.scheduler.wait()
        } else {
            None
        };
        let event = if let Some(delay) = wait {
            match events.recv_timeout(delay) {
                Ok(event) => event,
                Err(RecvTimeoutError::Timeout) => {
                    if let Some(job) = client.scheduler.dispatch() {
                        jobs.send(job)
                            .map_err(|_| io::Error::other("compiler stopped"))?;
                    }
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
            Event::Input(Message::Request(req)) => {
                send(request(&mut client, &mut state, req).into())?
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
                _ if state == State::Running => client.notify(note, send)?,
                _ => {}
            },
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
    let (jobs, work) = mpsc::sync_channel::<Job>(1);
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
    thread::Builder::new()
        .name("zil-compiler".into())
        .stack_size(8 << 20)
        .spawn(move || {
            let mut session = EditorSession::new();
            let trace = std::env::var_os("ZIL_LSP_TRACE").is_some();
            for job in work {
                let reply = job.run(&mut session, trace);
                if tx.send(Event::Done(Box::new(reply))).is_err() {
                    return;
                }
            }
        })?;
    let mut stdout = io::stdout().lock();
    serve(events, jobs, &mut |message| message.write(&mut stdout))
}

#[cfg(test)]
mod tests;
