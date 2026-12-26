use super::*;
use lsp_server::Notification;
use serde_json::{Value, json};
use std::time::Duration;
use zil_ide::CheckKind::{Parse, Verify};

const WAIT: Duration = Duration::from_secs(5);
const URI: &str = "file:///C:/work/a.zil";
const OTHER: &str = "file:///C:/work/b.zil";
const NAME: &str = "fn main() -> i32 { unknown }";
const TYPE: &str = "fn main() -> i32 { false }";

fn open(uri: &str, version: i32, text: &str) -> Notification {
    Notification::new(
        "textDocument/didOpen".into(),
        json!({
            "textDocument":{"uri":uri, "languageId":"zil", "version":version, "text":text}
        }),
    )
}

fn close(uri: &str) -> Notification {
    Notification::new(
        "textDocument/didClose".into(),
        json!({"textDocument":{"uri":uri}}),
    )
}

#[test]
fn delayed_verify_cannot_publish_after_a_burst_reopen_close_or_shutdown() {
    let (tx, events) = mpsc::channel();
    let (jobs, work) = mpsc::sync_channel(1);
    let (output, rx) = mpsc::channel();
    let server = thread::spawn(move || {
        serve(events, jobs, &mut |msg| {
            output.send(msg).unwrap();
            Ok(())
        })
        .unwrap()
    });
    let send = |msg| tx.send(Event::Input(msg)).unwrap();
    let request =
        |id: i32, method: &str, params| send(Request::new(id.into(), method.into(), params).into());
    let mut history = vec![];
    let mut barrier = |id: i32| loop {
        match rx.recv_timeout(WAIT).unwrap() {
            Message::Response(r) => {
                assert_eq!(r.id, id.into());
                assert_eq!(r.response_result.is_ok(), id == 1 || id == 5);
                break;
            }
            Message::Notification(n) if n.method == "textDocument/publishDiagnostics" => {
                let codes = n.params["diagnostics"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|d| d["code"].clone())
                    .collect::<Vec<_>>();
                history.push(json!([n.params["version"], codes]));
            }
            Message::Notification(n) => assert_eq!(n.method, "window/logMessage"),
            _ => panic!("unexpected request"),
        }
    };
    let mut compiler = EditorSession::new();
    let mut run = |kind| {
        let Work::Check(job) = work.recv_timeout(WAIT).unwrap() else {
            panic!("unexpected navigation")
        };
        assert_eq!(job.kind, kind);
        let reply = job.run(&mut compiler, false);
        let report = reply.response.report().compiler();
        assert_eq!(
            (report.prover_calls, report.external_solver_invocations),
            (0, 0)
        );
        if kind == Verify {
            assert_eq!(report.diagnostics.len(), 1)
        }
        Event::Done(Box::new(reply))
    };
    let change =
        |version: i32| {
            send(Notification::new("textDocument/didChange".into(), json!({
        "textDocument":{"uri":URI,"version":version}, "contentChanges":[{"text":TYPE}]
    })).into())
        };
    request(
        1,
        "initialize",
        json!({"capabilities":{"textDocument":{"publishDiagnostics":{"versionSupport":true}}}}),
    );
    barrier(1);
    send(Notification::new("initialized".into(), json!({})).into());
    send(open(URI, 1, NAME).into());
    tx.send(run(Parse)).unwrap();
    // Finish real compiler work, but release each reply only after the editor fence.
    let late = run(Verify);
    for v in 2..=33 {
        change(v);
    }
    request(2, "test/fence", Value::Null);
    barrier(2);
    tx.send(late).unwrap();
    tx.send(run(Parse)).unwrap();
    let late = run(Verify);
    send(close(URI).into());
    send(open(URI, 33, NAME).into());
    request(3, "test/fence", Value::Null);
    barrier(3);
    tx.send(late).unwrap();
    tx.send(run(Parse)).unwrap();
    tx.send(run(Verify)).unwrap();
    change(34);
    tx.send(run(Parse)).unwrap();
    let late = run(Verify);
    send(close(URI).into());
    request(4, "test/fence", Value::Null);
    barrier(4);
    tx.send(late).unwrap();
    send(open(URI, 1, TYPE).into());
    tx.send(run(Parse)).unwrap();
    let late = run(Verify);
    request(5, "shutdown", Value::Null);
    barrier(5);
    tx.send(late).unwrap();
    send(Notification::new("exit".into(), Value::Null).into());
    assert_eq!(server.join().unwrap(), ExitCode::SUCCESS);
    assert!(rx.try_recv().is_err());
    assert_eq!(
        history,
        [
            json!([1, []]),
            json!([33, []]),
            json!([33, []]),
            json!([33, ["E-NAME-UNRESOLVED"]]),
            json!([34, []]),
            json!([1, []]),
        ]
    );
}

#[test]
fn multiple_buffers_keep_local_parse_and_resume_verify_only_for_a_single_buffer() {
    let mut client = Client::default();
    let mut compiler = EditorSession::new();
    let mut sent = vec![];
    let mut output = |msg| {
        if let Message::Notification(n) = msg
            && n.method == "textDocument/publishDiagnostics"
        {
            assert!(n.params.get("version").is_none());
            sent.push(n.params);
        }
        Ok(())
    };
    client.notify(open(URI, 1, NAME), &mut output).unwrap();
    let job = client.scheduler.dispatch().unwrap();
    client
        .notify(open(OTHER, 1, "fn b() -> i32 { let a = ; 0 }"), &mut output)
        .unwrap();
    client
        .finish(job.run(&mut compiler, false), &mut output)
        .unwrap();
    let job = client.scheduler.dispatch().unwrap();
    assert_eq!(job.kind, Parse);
    client
        .finish(job.run(&mut compiler, false), &mut output)
        .unwrap();
    assert_eq!(client.scheduler.wait(), None);
    client.notify(close(OTHER), &mut output).unwrap();
    assert!(client.scheduler.wait().is_some());
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[0]["uri"], URI);
    assert_eq!(sent[1]["diagnostics"][0]["code"], "E-PARSE-EXPRESSION");
    assert_eq!(sent[2]["uri"], OTHER);
    assert_eq!(sent[2]["diagnostics"], json!([]));
}

#[test]
fn watcher_batch_is_atomic_and_invalidates_only_project_checks() {
    use zil_ide::{FileInput, Outcome};
    let mut client = Client::default();
    let mut sink = |_| Ok(());
    assert!(
        client
            .configure(Some(&json!({"zil":{"entries":[URI, "untitled:bad"]}})))
            .is_err()
    );
    assert!(client.scheduler.entries.is_none());
    client
        .configure(Some(&json!({"zil":{"entries":[URI]}})))
        .unwrap();
    let path = client
        .scheduler
        .entries
        .as_ref()
        .unwrap()
        .first()
        .unwrap()
        .clone();
    client.notify(open(URI, 1, NAME), &mut sink).unwrap();
    let mut session = EditorSession::new();
    let parse = client.scheduler.dispatch().unwrap();
    let pending = client.scheduler.workspace.request_project(&path).unwrap();
    let token = pending.cancellation();
    let late = pending.run(&mut session);
    let watch = |other| {
        Notification::new(
            "workspace/didChangeWatchedFiles".into(),
            json!({"changes":[{"uri":URI, "type":3},{"uri":other, "type":1}]}),
        )
    };
    client.notify(watch("untitled:bad"), &mut sink).unwrap();
    assert_eq!(client.scheduler.workspace.revision(), 1);
    assert!(!token.is_cancelled());
    client.notify(watch(OTHER), &mut sink).unwrap();
    assert!(token.is_cancelled());
    assert_eq!(client.scheduler.workspace.revision(), 2);
    assert_eq!(client.scheduler.workspace.finish(&late), Outcome::Stale);
    assert_eq!(
        client.scheduler.finish(&parse.run(&mut session, false)),
        Outcome::Partial
    );
    assert!(client.scheduler.wait().is_some());
    client.notify(close(URI), &mut sink).unwrap();
    assert!(matches!(
        client.scheduler.workspace.project_snapshot().input(&path),
        FileInput::Deleted
    ));
}

#[test]
fn navigation_cancellation_and_reopen_fence_delayed_worker_replies() {
    let (tx, events) = mpsc::channel();
    let (jobs, work) = mpsc::sync_channel(1);
    let (output, rx) = mpsc::channel();
    let server = thread::spawn(move || {
        serve(events, jobs, &mut |msg| {
            output.send(msg).unwrap();
            Ok(())
        })
        .unwrap()
    });
    let send = |msg| tx.send(Event::Input(msg)).unwrap();
    let request =
        |id: i32, method: &str, params| send(Request::new(id.into(), method.into(), params).into());
    let response = |id: i32| loop {
        if let Message::Response(r) = rx.recv_timeout(WAIT).unwrap() {
            assert_eq!(r.id, id.into());
            break r.response_result;
        }
    };
    request(1, "initialize", json!({"capabilities":{}}));
    response(1).unwrap();
    send(Notification::new("initialized".into(), json!({})).into());
    let text = "fn main() -> i32 { let value = 9; value }";
    send(open(URI, 1, text).into());
    let query = || {
        request(
            7,
            "textDocument/hover",
            json!({"textDocument":{"uri":URI},
        "position":{"line":0,"character":text.rfind("value").unwrap()}}),
        )
    };
    let mut session = EditorSession::new();
    let mut lookups = lookup::Lookups::default();
    let mut next_query = || loop {
        match work.recv_timeout(WAIT).unwrap() {
            Work::Check(job) => tx
                .send(Event::Done(Box::new(job.run(&mut session, false))))
                .unwrap(),
            Work::Navigate(q) => {
                let answer = lookups.run(&mut session, &q, false);
                assert!(matches!(answer, Ok(Some(_))), "{answer:?}");
                break (q, answer);
            }
        }
    };
    query();
    let (cancelled, late) = next_query();
    send(Notification::new("$/cancelRequest".into(), json!({"id":7})).into());
    assert_eq!(response(7).unwrap_err().code, -32800);
    assert!(cancelled.cancel.is_cancelled());
    query();
    tx.send(Event::Navigation(cancelled, late)).unwrap();
    let (stale, late) = next_query();
    send(close(URI).into());
    send(open(URI, 1, text).into());
    assert_eq!(response(7).unwrap_err().code, -32801);
    assert!(stale.cancel.is_cancelled());
    query();
    tx.send(Event::Navigation(stale, late)).unwrap();
    let (current, answer) = next_query();
    tx.send(Event::Navigation(current, answer)).unwrap();
    assert!(
        response(7).unwrap()["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("i32")
    );
    request(8, "shutdown", Value::Null);
    response(8).unwrap();
    send(Notification::new("exit".into(), Value::Null).into());
    assert_eq!(server.join().unwrap(), ExitCode::SUCCESS);
}
