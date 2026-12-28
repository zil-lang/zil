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
        serve(None, events, jobs, &mut |msg| {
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
    let mut lookups = lookup::Lookups::default();
    let mut run = |kind| {
        let Work::Check(job) = work.recv_timeout(WAIT).unwrap() else {
            panic!("unexpected navigation")
        };
        assert_eq!(job.kind, kind);
        let reply = job.run(&mut compiler, &mut lookups, false);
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
    let mut lookups = lookup::Lookups::default();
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
        .finish(job.run(&mut compiler, &mut lookups, false), &mut output)
        .unwrap();
    let job = client.scheduler.dispatch().unwrap();
    assert_eq!(job.kind, Parse);
    client
        .finish(job.run(&mut compiler, &mut lookups, false), &mut output)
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
        client
            .scheduler
            .finish(&parse.run(&mut session, &mut lookup::Lookups::default(), false)),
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
    delayed_query(None);
}

fn fixture_candidate(
    name: &str,
    kind: zil_driver::SymbolKind,
    detail: &str,
    span: zil_base::Span,
) -> zil_driver::CompletionCandidate {
    zil_driver::CompletionCandidate {
        name: name.into(),
        kind,
        detail: detail.into(),
        ty: detail.into(),
        signature: None,
        visibility: zil_driver::CompletionVisibility::Public,
        symbol: None,
        container: None,
        declaration: Some(zil_driver::SymbolLocation {
            file: span.file,
            full_span: span,
            selection_span: span,
        }),
    }
}

#[test]
fn completion_survives_a_parse_error_and_fences_late_replies() {
    use zil_base::Span;
    delayed_query(Some(|snapshot, file, offset, trigger| {
        assert_eq!(
            snapshot.status,
            zil_driver::SemanticQueryStatus::PartialWithErrors
        );
        assert_eq!(trigger, lsp_types::CompletionTriggerKind::TRIGGER_CHARACTER);
        assert_eq!(
            snapshot.source(file).unwrap().text.get(offset..),
            Some(" }")
        );
        Ok(zil_driver::CompletionResult {
            replace_span: Span::new(file, offset, offset),
            is_incomplete: true,
            items: vec![fixture_candidate(
                "value",
                zil_driver::SymbolKind::Field,
                "i32",
                Span::new(file, 22, 27),
            )],
        })
    }));
}

fn delayed_query(provider: Option<completion::Provider>) {
    let (tx, events) = mpsc::channel();
    let (jobs, work) = mpsc::sync_channel(1);
    let (output, rx) = mpsc::channel();
    let server = thread::spawn(move || {
        serve(provider, events, jobs, &mut |msg| {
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
    let caps = &response(1).unwrap()["capabilities"];
    send(Notification::new("initialized".into(), json!({})).into());
    let prefix = "fn main() -> i32 { let p = Part { value: 1 }; /*中😀*/ p.";
    let position = json!({"line":1,"character":prefix.encode_utf16().count()});
    let (text, method, params) = if provider.is_some() {
        assert_eq!(
            caps["completionProvider"]["triggerCharacters"],
            json!(["."])
        );
        (
            format!("pub struct Part {{ pub value: i32, }}\r\n{prefix} }}"),
            "textDocument/completion",
            json!({"textDocument":{"uri":URI},"position":position,
             "context":{"triggerKind":2,"triggerCharacter":"."}}),
        )
    } else {
        assert!(caps.get("completionProvider").is_none());
        let text = "fn main() -> i32 { let value = 9; value }";
        (
            text.to_owned(),
            "textDocument/hover",
            json!({"textDocument":{"uri":URI},
            "position":{"line":0,"character":text.rfind("value").unwrap()}}),
        )
    };
    send(open(URI, 1, &text).into());
    let query = || request(7, method, params.clone());
    let mut session = EditorSession::new();
    let mut lookups = lookup::Lookups::default();
    let mut next_query = || loop {
        match work.recv_timeout(WAIT).unwrap() {
            Work::Check(job) => tx
                .send(Event::Done(Box::new(job.run(
                    &mut session,
                    &mut lookups,
                    false,
                ))))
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
    request(9, method, params.clone());
    send(Notification::new("$/cancelRequest".into(), json!({"id":9})).into());
    assert_eq!(response(9).unwrap_err().code, -32800);
    send(Notification::new("$/cancelRequest".into(), json!({"id":7})).into());
    assert_eq!(response(7).unwrap_err().code, -32800);
    assert!(cancelled.cancel.is_cancelled());
    query();
    tx.send(Event::Navigation(cancelled, late)).unwrap();
    let (stale, late) = next_query();
    send(close(URI).into());
    send(open(URI, 1, &text).into());
    assert_eq!(response(7).unwrap_err().code, -32801);
    assert!(stale.cancel.is_cancelled());
    query();
    tx.send(Event::Navigation(stale, late)).unwrap();
    let (current, answer) = next_query();
    tx.send(Event::Navigation(current, answer)).unwrap();
    let result = response(7).unwrap();
    if provider.is_some() {
        assert_eq!(result["isIncomplete"], true);
        assert_eq!(
            result["items"][0]["textEdit"],
            json!({
                "newText":"value","range":{"start":position,"end":position}
            })
        );
        assert_eq!(result["items"][0]["kind"], 5);
    } else {
        assert!(
            result["contents"]["value"]
                .as_str()
                .unwrap()
                .contains("i32")
        );
    }
    request(8, "shutdown", Value::Null);
    response(8).unwrap();
    send(Notification::new("exit".into(), Value::Null).into());
    assert_eq!(server.join().unwrap(), ExitCode::SUCCESS);
}

#[test]
fn shared_completion_requires_identical_origins_and_document_revision() {
    use protocol::navigation::Hit;
    use zil_base::Span;
    let mut client = Client {
        completion: Some(|snapshot, file, offset, trigger| {
            let origin = if trigger == lsp_types::CompletionTriggerKind::INVOKED {
                Span::new(file, 7, 11)
            } else {
                Span::new(snapshot.file_id_for_path(&snapshot.entry).unwrap(), 17, 21)
            };
            Ok(zil_driver::CompletionResult {
                replace_span: Span::new(file, offset, offset),
                is_incomplete: false,
                items: vec![fixture_candidate(
                    "read",
                    zil_driver::SymbolKind::Function,
                    "fn read() -> i32",
                    origin,
                )],
            })
        }),
        ..Default::default()
    };
    let model = "file:///C:/work/model.zil";
    client
        .configure(Some(&json!({"zil":{"entries":[URI,OTHER]}})))
        .unwrap();
    for entry in [URI, OTHER] {
        client
            .notify(
                open(entry, 1, "import model; fn read() -> i32 { model.read() }"),
                &mut |_| Ok(()),
            )
            .unwrap();
    }
    client
        .notify(
            open(model, 1, "pub fn read() -> i32 { 2 }"),
            &mut |_| Ok(()),
        )
        .unwrap();
    let mut session = EditorSession::new();
    let mut lookups = lookup::Lookups::default();
    let mut pending = Pending::default();
    let req = |kind: i32| {
        Request::new(
            7.into(),
            "textDocument/completion".into(),
            json!({
                "textDocument":{"uri":model},"position":{"line":0,"character":7},"context":{"triggerKind":kind}
            }),
        )
    };
    for kind in [1, 3] {
        let q = pending.start(&client, req(kind)).unwrap();
        let answer = lookups.run(&mut session, &q, false).unwrap();
        assert_eq!(matches!(answer, Some(Hit::Completion(_))), kind == 1);
        pending.finish(&client, &q, Ok(answer)).unwrap();
    }
    let q = pending.start(&client, req(1)).unwrap();
    let answer = lookups.run(&mut session, &q, false);
    client.notify(close(OTHER), &mut |_| Ok(())).unwrap();
    let response = pending.finish(&client, &q, answer).unwrap();
    assert_eq!(response.response_result.unwrap_err().code, -32801);
}

#[test]
fn completion_distinguishes_empty_unavailable_and_invalid_results() {
    use zil_driver::DiagnosticOutcome::{Cancelled, InternalError, ResourceLimit, Unsupported};
    let mut client = Client::default();
    client.notify(open(URI, 1, NAME), &mut |_| Ok(())).unwrap();
    let mut pending = Pending::default();
    let mut session = EditorSession::new();
    let mut lookups = lookup::Lookups::default();
    let mut ask = |provider: completion::Provider| {
        client.completion = Some(provider);
        let req = Request::new(
            3.into(),
            "textDocument/completion".into(),
            json!({
                "textDocument":{"uri":URI},"position":{"line":0,"character":0}
            }),
        );
        let q = pending.start(&client, req).unwrap();
        let answer = lookups.run(&mut session, &q, false);
        pending.finish(&client, &q, answer).unwrap().response_result
    };
    fn empty(
        _: &zil_driver::SemanticQuerySnapshot,
        file: zil_base::FileId,
        offset: usize,
        _: lsp_types::CompletionTriggerKind,
    ) -> Result<zil_driver::CompletionResult, zil_driver::DiagnosticOutcome> {
        Ok(zil_driver::CompletionResult {
            replace_span: zil_base::Span::new(file, offset, offset),
            is_incomplete: false,
            items: vec![],
        })
    }
    assert_eq!(
        ask(empty).unwrap(),
        json!({"isIncomplete":false,"items":[]})
    );
    assert_eq!(ask(|_, _, _, _| Err(Unsupported)).unwrap(), Value::Null);
    assert_eq!(ask(|_, _, _, _| Err(Cancelled)).unwrap_err().code, -32800);
    assert_eq!(
        ask(|_, _, _, _| Err(ResourceLimit)).unwrap_err().code,
        -32803
    );
    assert_eq!(
        ask(|_, _, _, _| Err(InternalError)).unwrap_err().code,
        -32603
    );
    let stale = ask(|snapshot, _, offset, trigger| {
        empty(snapshot, zil_base::FileId(u32::MAX), offset, trigger)
    });
    assert_eq!(stale.unwrap_err().code, -32801);
    assert_eq!(ask(empty).unwrap()["items"], json!([]));
}

#[test]
fn interactive_queries_answer_immediately_while_verify_is_paused_before_layer1_check() {
    let dir = std::env::temp_dir().join(format!("zil-e10-pause-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let main_path = dir.join("main.zil");
    let model_path = dir.join("model.zil");
    let main_src =
        "import model;\npub fn main() -> i32 { let res = model.compute(10); return i32(res); }\n";
    let model_src = "pub fn compute(v: i64) -> i64 { let out: i64 = v + 1; return out; }\n";
    std::fs::write(&main_path, main_src).unwrap();
    std::fs::write(&model_path, model_src).unwrap();
    let main_uri = protocol::disk_uri(main_path.to_str().unwrap()).unwrap();
    let model_uri = protocol::disk_uri(model_path.to_str().unwrap()).unwrap();

    let (tx, events) = mpsc::sync_channel(32);
    let (jobs, work) = mpsc::sync_channel::<Work>(1);
    let (output, rx) = mpsc::channel();
    let snapshots = Arc::new(lookup::SharedSnapshots::default());
    let server_snapshots = Arc::clone(&snapshots);
    let server_tx = tx.clone();
    let server = thread::spawn(move || {
        serve_with_snapshots(
            Some(completion::compiler_batch),
            events,
            Some(server_tx),
            jobs,
            server_snapshots,
            false,
            &mut |msg| {
                output.send(msg).unwrap();
                Ok(())
            },
        )
        .unwrap()
    });

    // Controlled worker: pauses Verify inside the early snapshot hook (after Types,
    // BEFORE Solve/Verify) until `release_rx` fires!
    let (paused_tx, paused_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (verify_done_tx, verify_done_rx) = mpsc::channel::<(String, usize, bool)>();
    let worker_tx = tx.clone();
    let worker_snapshots = Arc::clone(&snapshots);
    let worker = thread::spawn(move || {
        let mut session = EditorSession::new();
        let mut lookups = lookup::Lookups::with_shared(worker_snapshots);
        for item in work {
            let ev = match item {
                Work::Check(job) => {
                    let is_verify = job.kind == Verify;
                    let reply = job.run_with_notify(&mut session, &mut lookups, false, &mut || {
                        let _ = worker_tx.try_send(Event::SnapshotPublished);
                        if is_verify {
                            let _ = paused_tx.send(());
                            let _ = release_rx.recv_timeout(WAIT);
                        }
                    });
                    if is_verify {
                        let rep = reply.response.report().compiler();
                        let _ = verify_done_tx.send((
                            rep.status.as_str().to_owned(),
                            rep.verification_runs,
                            rep.status == zil_base::ResultCategory::Cancelled,
                        ));
                    }
                    Event::Done(Box::new(reply))
                }
                Work::Navigate(q) => {
                    let ans = lookups.run(&mut session, &q, false);
                    Event::Navigation(q, ans)
                }
            };
            if worker_tx.send(ev).is_err() {
                break;
            }
        }
    });

    let send = |msg| tx.send(Event::Input(msg)).unwrap();
    let req = |id: i32, method: &str, params: Value| {
        send(Request::new(id.into(), method.into(), params).into());
    };
    let next_resp = |id: i32| loop {
        match rx.recv_timeout(WAIT).unwrap() {
            Message::Response(r) if r.id == id.into() => break r.response_result,
            Message::Notification(_) => continue,
            other => panic!("unexpected message while waiting for {id}: {other:?}"),
        }
    };

    req(
        1,
        "initialize",
        json!({
            "capabilities": {},
            "initializationOptions": {"zil": {"entries": [main_uri]}}
        }),
    );
    next_resp(1).unwrap();
    send(Notification::new("initialized".into(), json!({})).into());
    send(open(model_uri.as_str(), 1, model_src).into());

    // Wait until Verify has published its early TypedUnverified snapshot and is
    // deterministically paused BEFORE Solve/Verify!
    paused_rx.recv_timeout(WAIT).unwrap();
    assert!(
        verify_done_rx.try_recv().is_err(),
        "Verify must still be paused before Layer-1 check"
    );

    let out_pos = model_src.rfind("out").unwrap() + 1;
    let pos = json!({"line": 0, "character": out_pos});
    req(
        10,
        "textDocument/completion",
        json!({"textDocument": {"uri": model_uri}, "position": pos}),
    );
    let comp = next_resp(10).unwrap();
    assert!(
        comp["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["label"] == "out"),
        "completion must succeed while Verify is paused: {comp}"
    );

    req(
        11,
        "textDocument/hover",
        json!({"textDocument": {"uri": model_uri}, "position": pos}),
    );
    let hover = next_resp(11).unwrap();
    assert!(
        hover["contents"]["value"].as_str().unwrap().contains("i64"),
        "hover must succeed while Verify is paused: {hover}"
    );

    req(
        12,
        "textDocument/definition",
        json!({"textDocument": {"uri": model_uri}, "position": pos}),
    );
    let def = next_resp(12).unwrap();
    assert_eq!(def["uri"], model_uri.as_str());
    assert!(
        verify_done_rx.try_recv().is_err(),
        "all three interactive queries must have completed BEFORE Verify was unpaused"
    );

    // Release Verify and confirm it completes uncancelled with verification_runs == 1.
    release_tx.send(()).unwrap();
    let (status, runs, cancelled) = verify_done_rx.recv_timeout(WAIT).unwrap();
    assert_eq!(status, "Success");
    assert_eq!(runs, 1);
    assert!(!cancelled);

    req(99, "shutdown", Value::Null);
    next_resp(99).unwrap();
    send(Notification::new("exit".into(), Value::Null).into());
    assert_eq!(server.join().unwrap(), ExitCode::SUCCESS);
    drop(tx);
    worker.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cancel_and_edit_while_verify_paused_never_leak_stale_snapshots_or_starve_verify() {
    let dir = std::env::temp_dir().join(format!("zil-e10-cancel-edit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let main_path = dir.join("main.zil");
    let model_path = dir.join("model.zil");
    let main_src = "import model;\npub fn main() -> i32 { let x = model.val(); return 0; }\n";
    let model_v1 = "pub fn val() -> i64 { return 1; }\n";
    let model_v2 = "pub fn val() -> bool { return true; }\n";
    std::fs::write(&main_path, main_src).unwrap();
    std::fs::write(&model_path, model_v1).unwrap();
    let main_uri = protocol::disk_uri(main_path.to_str().unwrap()).unwrap();
    let model_uri = protocol::disk_uri(model_path.to_str().unwrap()).unwrap();

    let (tx, events) = mpsc::sync_channel(32);
    let (jobs, work) = mpsc::sync_channel::<Work>(1);
    let (output, rx) = mpsc::channel();
    let snapshots = Arc::new(lookup::SharedSnapshots::default());
    let server_snapshots = Arc::clone(&snapshots);
    let server_tx = tx.clone();
    let server = thread::spawn(move || {
        serve_with_snapshots(
            Some(completion::compiler_batch),
            events,
            Some(server_tx),
            jobs,
            server_snapshots,
            false,
            &mut |msg| {
                output.send(msg).unwrap();
                Ok(())
            },
        )
        .unwrap()
    });

    let (rev1_paused_tx, rev1_paused_rx) = mpsc::channel::<()>();
    let (rev1_release_tx, rev1_release_rx) = mpsc::channel::<()>();
    let (verify_log_tx, verify_log_rx) = mpsc::channel::<(u64, String, usize)>();
    let worker_tx = tx.clone();
    let worker_snapshots = Arc::clone(&snapshots);
    let worker = thread::spawn(move || {
        let mut session = EditorSession::new();
        let mut lookups = lookup::Lookups::with_shared(worker_snapshots);
        for item in work {
            let ev = match item {
                Work::Check(job) => {
                    let is_verify = job.kind == Verify;
                    let rev = job.revision();
                    let reply = job.run_with_notify(&mut session, &mut lookups, false, &mut || {
                        let _ = worker_tx.try_send(Event::SnapshotPublished);
                        if is_verify && rev == 2 {
                            let _ = rev1_paused_tx.send(());
                            let _ = rev1_release_rx.recv_timeout(WAIT);
                        }
                    });
                    if is_verify {
                        let rep = reply.response.report().compiler();
                        let _ = verify_log_tx.send((
                            rev,
                            rep.status.as_str().to_owned(),
                            rep.verification_runs,
                        ));
                    }
                    Event::Done(Box::new(reply))
                }
                Work::Navigate(q) => {
                    let ans = lookups.run(&mut session, &q, false);
                    Event::Navigation(q, ans)
                }
            };
            if worker_tx.send(ev).is_err() {
                break;
            }
        }
    });

    let send = |msg| tx.send(Event::Input(msg)).unwrap();
    let req = |id: i32, method: &str, params: Value| {
        send(Request::new(id.into(), method.into(), params).into());
    };
    let next_resp = |id: i32| loop {
        match rx.recv_timeout(WAIT).unwrap() {
            Message::Response(r) if r.id == id.into() => break r.response_result,
            Message::Notification(_) => continue,
            other => panic!("unexpected message while waiting for {id}: {other:?}"),
        }
    };

    req(
        1,
        "initialize",
        json!({
            "capabilities": {},
            "initializationOptions": {"zil": {"entries": [main_uri]}}
        }),
    );
    next_resp(1).unwrap();
    send(Notification::new("initialized".into(), json!({})).into());
    // Open main (rev 1) and model (rev 2) so Verify(rev 2) pauses after early publish.
    send(open(main_uri.as_str(), 1, main_src).into());
    send(open(model_uri.as_str(), 1, model_v1).into());
    rev1_paused_rx.recv_timeout(WAIT).unwrap();

    // Hover on `x` at rev 2 answers `i64` immediately while Verify(rev 2) is paused.
    let x_pos =
        json!({"line": 1, "character": main_src.lines().nth(1).unwrap().find("x =").unwrap()});
    req(
        10,
        "textDocument/hover",
        json!({"textDocument": {"uri": main_uri}, "position": x_pos}),
    );
    assert!(
        next_resp(10).unwrap()["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("i64")
    );

    // Edit model to return `bool` (rev 3) while rev 2 Verify is paused:
    // rev 2 must be cancelled (never leaking stale i64 into rev 3), and rev 3 must return `bool`.
    send(
        Notification::new(
            "textDocument/didChange".into(),
            json!({
                "textDocument": {"uri": model_uri, "version": 2},
                "contentChanges": [{"text": model_v2}]
            }),
        )
        .into(),
    );
    // Synchronize on the server event loop so didChange is processed and the old
    // worker token is cancelled deterministically before releasing the pause.
    req(77, "test/fence", Value::Null);
    assert_eq!(next_resp(77).unwrap_err().code, -32601);
    rev1_release_tx.send(()).unwrap();

    let (rev_old, status_old, runs_old) = verify_log_rx.recv_timeout(WAIT).unwrap();
    assert_eq!(rev_old, 2);
    assert_eq!(status_old, "Cancelled");
    assert_eq!(runs_old, 0);

    let (rev_new, status_new, runs_new) = verify_log_rx.recv_timeout(WAIT).unwrap();
    assert_eq!(rev_new, 3);
    assert_eq!(status_new, "Success");
    assert_eq!(runs_new, 1);

    req(
        11,
        "textDocument/hover",
        json!({"textDocument": {"uri": main_uri}, "position": x_pos}),
    );
    let hover_v2 = next_resp(11).unwrap();
    assert!(
        hover_v2["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("bool"),
        "rev 3 hover must see bool, never stale i64: {hover_v2}"
    );

    req(99, "shutdown", Value::Null);
    next_resp(99).unwrap();
    send(Notification::new("exit".into(), Value::Null).into());
    assert_eq!(server.join().unwrap(), ExitCode::SUCCESS);
    drop(tx);
    worker.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn multi_entry_shared_dependency_waits_for_both_roots_while_own_entry_answers_immediately() {
    let dir = std::env::temp_dir().join(format!("zil-e10-multi-entry-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let a_path = dir.join("a.zil");
    let b_path = dir.join("b.zil");
    let model_path = dir.join("model.zil");
    let a_src =
        "import model;\npub fn main() -> i32 { let a_val = model.read(); return i32(a_val); }\n";
    let b_src =
        "import model;\npub fn main() -> i32 { let b_val = model.read(); return i32(b_val); }\n";
    let model_src = "pub fn read() -> i64 { return 7; }\n";
    std::fs::write(&a_path, a_src).unwrap();
    std::fs::write(&b_path, b_src).unwrap();
    std::fs::write(&model_path, model_src).unwrap();
    let a_uri = protocol::disk_uri(a_path.to_str().unwrap()).unwrap();
    let b_uri = protocol::disk_uri(b_path.to_str().unwrap()).unwrap();
    let model_uri = protocol::disk_uri(model_path.to_str().unwrap()).unwrap();

    let (tx, events) = mpsc::sync_channel(32);
    let (jobs, work) = mpsc::sync_channel::<Work>(1);
    let (output, rx) = mpsc::channel();
    let snapshots = Arc::new(lookup::SharedSnapshots::default());
    let server_snapshots = Arc::clone(&snapshots);
    let server_tx = tx.clone();
    let server = thread::spawn(move || {
        serve_with_snapshots(
            Some(completion::compiler_batch),
            events,
            Some(server_tx),
            jobs,
            server_snapshots,
            false,
            &mut |msg| {
                output.send(msg).unwrap();
                Ok(())
            },
        )
        .unwrap()
    });

    let (paused_tx, paused_rx) = mpsc::channel::<String>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let worker_tx = tx.clone();
    let worker_snapshots = Arc::clone(&snapshots);
    let worker = thread::spawn(move || {
        let mut session = EditorSession::new();
        let mut lookups = lookup::Lookups::with_shared(worker_snapshots);
        for item in work {
            let ev = match item {
                Work::Check(job) => {
                    let is_verify = job.kind == Verify;
                    let entry_name = std::path::Path::new(&job.path)
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned();
                    let reply = job.run_with_notify(&mut session, &mut lookups, false, &mut || {
                        let _ = worker_tx.try_send(Event::SnapshotPublished);
                        if is_verify {
                            let _ = paused_tx.send(entry_name.clone());
                            let _ = release_rx.recv_timeout(WAIT);
                        }
                    });
                    Event::Done(Box::new(reply))
                }
                Work::Navigate(q) => {
                    let ans = lookups.run(&mut session, &q, false);
                    Event::Navigation(q, ans)
                }
            };
            if worker_tx.send(ev).is_err() {
                break;
            }
        }
    });

    let send = |msg| tx.send(Event::Input(msg)).unwrap();
    let req = |id: i32, method: &str, params: Value| {
        send(Request::new(id.into(), method.into(), params).into());
    };
    let next_resp = |id: i32| loop {
        match rx.recv_timeout(WAIT).unwrap() {
            Message::Response(r) if r.id == id.into() => break r.response_result,
            Message::Notification(_) => continue,
            other => panic!("unexpected message while waiting for {id}: {other:?}"),
        }
    };

    req(
        1,
        "initialize",
        json!({
            "capabilities": {},
            "initializationOptions": {"zil": {"entries": [a_uri, b_uri]}}
        }),
    );
    next_resp(1).unwrap();
    send(Notification::new("initialized".into(), json!({})).into());
    send(open(a_uri.as_str(), 1, a_src).into());
    send(open(model_uri.as_str(), 1, model_src).into());

    // Entry `a.zil` pauses after publishing its early snapshot.
    assert_eq!(paused_rx.recv_timeout(WAIT).unwrap(), "a.zil");

    // 1. Hover on `a.zil`'s own file answers IMMEDIATELY even though `b.zil` hasn't run!
    let a_col = a_src.lines().nth(1).unwrap().find("a_val").unwrap() + 1;
    req(
        10,
        "textDocument/hover",
        json!({"textDocument": {"uri": a_uri}, "position": {"line": 1, "character": a_col}}),
    );
    assert!(
        next_resp(10).unwrap()["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("i64")
    );

    // 2. Hover on shared `model.zil` MUST wait for `b.zil` agreement (must NOT answer yet).
    let m_col = model_src.find("read").unwrap() + 1;
    req(
        11,
        "textDocument/hover",
        json!({"textDocument": {"uri": model_uri}, "position": {"line": 0, "character": m_col}}),
    );
    req(12, "test/fence", Value::Null);
    assert_eq!(next_resp(12).unwrap_err().code, -32601);
    assert!(
        rx.try_recv().is_err(),
        "shared dependency query must wait until all configured entries are published"
    );

    // 3. Reverse-order HOL check: a ready hover on `a.zil` queued BEHIND waiting shared
    //    query #11 MUST answer immediately without waiting for `b.zil`!
    req(
        13,
        "textDocument/hover",
        json!({"textDocument": {"uri": a_uri}, "position": {"line": 1, "character": a_col}}),
    );
    req(14, "test/fence", Value::Null);
    let mut done_local = false;
    let mut done_fence = false;
    while !done_local || !done_fence {
        match rx.recv_timeout(WAIT).unwrap() {
            Message::Response(r) if r.id == 13.into() => {
                assert!(
                    r.response_result.unwrap()["contents"]["value"]
                        .as_str()
                        .unwrap()
                        .contains("i64")
                );
                done_local = true;
            }
            Message::Response(r) if r.id == 14.into() => done_fence = true,
            Message::Notification(_) => continue,
            r => panic!("shared result was not ready: {r:?}"),
        }
    }
    assert!(
        done_local && done_fence,
        "ready own hover must not be head-of-line blocked by waiting shared query"
    );

    // 4. Queue a second waiting shared query #15, cancel #11 independently, and confirm
    //    #15 remains intact and answers once `b.zil` publishes (and ID 11 can be reused).
    req(
        15,
        "textDocument/hover",
        json!({"textDocument": {"uri": model_uri}, "position": {"line": 0, "character": m_col}}),
    );
    send(Notification::new("$/cancelRequest".into(), json!({"id": 11})).into());
    assert_eq!(next_resp(11).unwrap_err().code, -32800);
    // Reuse cancelled ID 11 for a ready own-entry hover while #15 is still waiting.
    req(
        11,
        "textDocument/hover",
        json!({"textDocument": {"uri": a_uri}, "position": {"line": 1, "character": a_col}}),
    );
    assert!(
        next_resp(11).unwrap()["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("i64")
    );

    // 5. Unpause `a.zil` -> `b.zil` starts and publishes its early snapshot ->
    //    the queued `model.zil` hover #15 answers IMMEDIATELY while `b.zil` is still paused!
    release_tx.send(()).unwrap();
    assert_eq!(paused_rx.recv_timeout(WAIT).unwrap(), "b.zil");
    assert!(
        next_resp(15).unwrap()["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("i64")
    );
    release_tx.send(()).unwrap();

    req(99, "shutdown", Value::Null);
    next_resp(99).unwrap();
    send(Notification::new("exit".into(), Value::Null).into());
    assert_eq!(server.join().unwrap(), ExitCode::SUCCESS);
    drop(tx);
    worker.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn did_save_reuses_inflight_and_verified_checks_and_rechecks_unwatched_disk_drift() {
    let dir = std::env::temp_dir().join(format!("zil-e10-didsave-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let main_path = dir.join("main.zil");
    let model_path = dir.join("model.zil");
    let main_src = "import model;\npub fn main() -> i32 { let x = model.read(); return 0; }\n";
    let model_v1 = "pub fn read() -> i64 { return 42; }\n";
    let model_v2 = "pub fn read() -> bool { return true; }\n";
    std::fs::write(&main_path, main_src).unwrap();
    std::fs::write(&model_path, model_v1).unwrap();
    let main_uri = protocol::disk_uri(main_path.to_str().unwrap()).unwrap();

    let (tx, events) = mpsc::sync_channel(32);
    let (jobs, work) = mpsc::sync_channel::<Work>(1);
    let (output, rx) = mpsc::channel();
    let snapshots = Arc::new(lookup::SharedSnapshots::default());
    let server_snapshots = Arc::clone(&snapshots);
    let server_tx = tx.clone();
    let server = thread::spawn(move || {
        serve_with_snapshots(
            Some(completion::compiler_batch),
            events,
            Some(server_tx),
            jobs,
            server_snapshots,
            false,
            &mut |msg| {
                output.send(msg).unwrap();
                Ok(())
            },
        )
        .unwrap()
    });

    let (paused_tx, paused_rx) = mpsc::channel::<u64>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (verify_log_tx, verify_log_rx) = mpsc::channel::<(u64, String, usize)>();
    let worker_tx = tx.clone();
    let worker_snapshots = Arc::clone(&snapshots);
    let worker = thread::spawn(move || {
        let mut session = EditorSession::new();
        let mut lookups = lookup::Lookups::with_shared(worker_snapshots);
        for item in work {
            let ev = match item {
                Work::Check(job) => {
                    let is_verify = job.kind == Verify;
                    let rev = job.revision();
                    let reply = job.run_with_notify(&mut session, &mut lookups, false, &mut || {
                        let _ = worker_tx.try_send(Event::SnapshotPublished);
                        if is_verify && rev == 1 {
                            let _ = paused_tx.send(rev);
                            let _ = release_rx.recv_timeout(WAIT);
                        }
                    });
                    if is_verify {
                        let c = reply.response.report().compiler();
                        let _ = verify_log_tx.send((
                            rev,
                            c.status.as_str().to_owned(),
                            c.verification_runs,
                        ));
                    }
                    Event::Done(Box::new(reply))
                }
                Work::Navigate(q) => {
                    let ans = lookups.run(&mut session, &q, false);
                    Event::Navigation(q, ans)
                }
            };
            if worker_tx.send(ev).is_err() {
                break;
            }
        }
    });

    let send = |msg| tx.send(Event::Input(msg)).unwrap();
    let req = |id: i32, method: &str, params: Value| {
        send(Request::new(id.into(), method.into(), params).into());
    };
    let next_resp = |id: i32| loop {
        match rx.recv_timeout(WAIT).unwrap() {
            Message::Response(r) if r.id == id.into() => break r.response_result,
            Message::Notification(_) => continue,
            other => panic!("unexpected message while waiting for {id}: {other:?}"),
        }
    };

    req(
        1,
        "initialize",
        json!({
            "capabilities": {},
            "initializationOptions": {"zil": {"entries": [main_uri]}}
        }),
    );
    let init = next_resp(1).unwrap();
    assert_eq!(
        init["capabilities"]["textDocumentSync"]["save"]["includeText"],
        json!(false),
        "initialize must advertise save capability: {init}"
    );
    send(Notification::new("initialized".into(), json!({})).into());
    send(open(main_uri.as_str(), 1, main_src).into());

    // 1. Pause rev 1 Verify in-flight; send didSave with unchanged disk -> must reuse
    //    the in-flight Verify without cancelling or duplicating it.
    assert_eq!(paused_rx.recv_timeout(WAIT).unwrap(), 1);
    send(
        Notification::new(
            "textDocument/didSave".into(),
            json!({"textDocument": {"uri": main_uri}}),
        )
        .into(),
    );
    req(2, "test/fence", Value::Null);
    assert_eq!(next_resp(2).unwrap_err().code, -32601);
    release_tx.send(()).unwrap();
    assert_eq!(
        verify_log_rx.recv_timeout(WAIT).unwrap(),
        (1, "Success".to_owned(), 1)
    );

    // 2. Send didSave after rev 1 already verified cleanly with unchanged disk -> 0 extra verifies.
    send(
        Notification::new(
            "textDocument/didSave".into(),
            json!({"textDocument": {"uri": main_uri}}),
        )
        .into(),
    );
    req(3, "test/fence", Value::Null);
    assert_eq!(next_resp(3).unwrap_err().code, -32601);
    assert!(
        verify_log_rx
            .recv_timeout(Duration::from_millis(160))
            .is_err(),
        "didSave with unchanged disk must not duplicate completed Verify"
    );

    let x_pos =
        json!({"line": 1, "character": main_src.lines().nth(1).unwrap().find("x =").unwrap()});
    req(
        4,
        "textDocument/hover",
        json!({"textDocument": {"uri": main_uri}, "position": x_pos}),
    );
    assert!(
        next_resp(4).unwrap()["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("i64")
    );

    // 3. Mutate disk dependency without any watcher event, then send didSave ->
    //    must detect disk drift, run immediate Verify, and return fresh `bool`.
    std::fs::write(&model_path, model_v2).unwrap();
    send(
        Notification::new(
            "textDocument/didSave".into(),
            json!({"textDocument": {"uri": main_uri}}),
        )
        .into(),
    );
    assert_eq!(
        verify_log_rx.recv_timeout(WAIT).unwrap(),
        (2, "Success".to_owned(), 1)
    );
    req(
        5,
        "textDocument/hover",
        json!({"textDocument": {"uri": main_uri}, "position": x_pos}),
    );
    let hover_after = next_resp(5).unwrap();
    assert!(
        hover_after["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("bool"),
        "didSave after unobserved disk change must expose fresh bool: {hover_after}"
    );

    req(99, "shutdown", Value::Null);
    next_resp(99).unwrap();
    send(Notification::new("exit".into(), Value::Null).into());
    assert_eq!(server.join().unwrap(), ExitCode::SUCCESS);
    drop(tx);
    worker.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn did_save_does_not_trigger_duplicate_verify() {
    let (tx, events) = mpsc::channel();
    let (jobs, work) = mpsc::sync_channel(1);
    let (output, rx) = mpsc::channel();
    let server = thread::spawn(move || {
        serve(None, events, jobs, &mut |msg| {
            output.send(msg).unwrap();
            Ok(())
        })
        .unwrap()
    });
    let send = |msg| tx.send(Event::Input(msg)).unwrap();
    let req = |id: i32, method: &str, params: Value| {
        send(Request::new(id.into(), method.into(), params).into());
    };
    let next_resp = |id: i32| loop {
        if let Message::Response(r) = rx.recv_timeout(WAIT).unwrap() {
            assert_eq!(r.id, id.into());
            break r.response_result;
        }
    };

    req(1, "initialize", json!({"capabilities": {}}));
    next_resp(1).unwrap();
    send(Notification::new("initialized".into(), json!({})).into());
    send(open(URI, 1, "pub fn main() -> i32 { return 0; }").into());

    let mut session = EditorSession::new();
    let mut lookups = lookup::Lookups::default();
    for expected in [Parse, Verify] {
        let Work::Check(job) = work.recv_timeout(WAIT).unwrap() else {
            panic!("expected check job");
        };
        assert_eq!(job.kind, expected);
        tx.send(Event::Done(Box::new(job.run(
            &mut session,
            &mut lookups,
            false,
        ))))
        .unwrap();
    }

    // Send textDocument/didSave: must NOT schedule another Parse or Verify.
    send(
        Notification::new(
            "textDocument/didSave".into(),
            json!({"textDocument": {"uri": URI}}),
        )
        .into(),
    );
    assert!(
        work.recv_timeout(Duration::from_millis(160)).is_err(),
        "didSave must not trigger duplicate Parse or Verify"
    );

    req(2, "shutdown", Value::Null);
    next_resp(2).unwrap();
    send(Notification::new("exit".into(), Value::Null).into());
    assert_eq!(server.join().unwrap(), ExitCode::SUCCESS);
}
