use std::{fs, path::PathBuf, sync::Arc};
use zil_base::ResultCategory;
use zil_driver::{CompileOptions, ProjectManifest};
use zil_ide::{
    CheckKind::{Parse, Verify},
    Edit, EditorSession, Outcome, Publication, Workspace,
};

const MAIN: &str = "main.zil";
const BAD: &str = "fn main() -> i32 { missing }";
const OK: &str = "fn main() -> i32 { 1 }";

fn drain(ws: &mut Workspace) -> Vec<Publication> {
    let mut result = vec![];
    ws.publish(|p| result.push(p));
    result
}

fn replace(ws: &mut Workspace, version: i32, text: &str) {
    ws.change(MAIN, version, &[Edit { range: None, text }])
        .unwrap();
}

#[test]
fn published_errors_are_replaced_withdrawn_and_never_sent_after_edits() {
    let mut ws = Workspace::default();
    let mut session = EditorSession::new();
    ws.open(MAIN, 1, OK).unwrap();
    for (v, text, expected) in [(1, OK, 0), (2, BAD, 1), (3, OK, 0), (4, BAD, 1)] {
        if v != 1 {
            replace(&mut ws, v, text);
        }
        let result = ws.request(MAIN, Verify).unwrap().run(&mut session);
        assert_eq!(ws.finish(&result), Outcome::Complete);
        assert_eq!(ws.finish(&result), Outcome::Stale);
        let batch = drain(&mut ws);
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].diagnostics.len(), expected);
        assert_eq!(batch[0].path, MAIN);
        assert_eq!(batch[0].revision, ws.revision());
        assert_eq!(batch[0].version, Some(v));
        let repeated = ws.request(MAIN, Verify).unwrap().run(&mut session);
        assert_eq!(ws.finish(&repeated), Outcome::Complete);
        assert!(drain(&mut ws).is_empty());
    }
    ws.close(MAIN).unwrap();
    let closed = drain(&mut ws);
    assert_eq!(closed.len(), 1);
    assert!(closed[0].diagnostics.is_empty());
    assert_eq!(closed[0].version, None);
    ws.open(MAIN, 1, BAD).unwrap();
    let queued = ws.request(MAIN, Verify).unwrap().run(&mut session);
    assert_eq!(ws.finish(&queued), Outcome::Complete);
    replace(&mut ws, 2, OK);
    assert!(drain(&mut ws).is_empty());
}

#[test]
fn late_parse_cannot_clear_semantic_errors_or_duplicate_warnings() {
    let mut ws = Workspace::default();
    let mut session = EditorSession::new();
    ws.open(MAIN, 1, "fn main() -> i32 { let x = 1;; missing }")
        .unwrap();
    let parse = ws.request(MAIN, Parse).unwrap().run(&mut session);
    let verify = ws.request(MAIN, Verify).unwrap().run(&mut session);
    assert_eq!(ws.finish(&verify), Outcome::Complete);
    let batch = drain(&mut ws);
    let codes: Vec<_> = batch[0]
        .diagnostics
        .iter()
        .map(|d| d.raw.code.as_str())
        .collect();
    assert_eq!(codes, ["W-PARSE-REDUNDANT-SEMICOLON", "E-NAME-UNRESOLVED"]);
    assert_eq!(ws.finish(&parse), Outcome::Partial);
    assert!(drain(&mut ws).is_empty());
}

#[test]
fn cancellation_and_resource_exhaustion_are_not_clean_results() {
    let mut ws = Workspace::default();
    let mut session = EditorSession::new();
    ws.open(MAIN, 1, BAD).unwrap();
    let result = ws.request(MAIN, Verify).unwrap().run(&mut session);
    assert_eq!(ws.finish(&result), Outcome::Complete);
    assert_eq!(drain(&mut ws)[0].diagnostics.len(), 1);
    for before in [true, false] {
        let req = ws.request(MAIN, Verify).unwrap();
        let cancel = req.cancellation();
        if before {
            cancel.cancel();
        }
        let response = req.run(&mut session);
        if before {
            assert_eq!(
                response.report().compiler().status,
                ResultCategory::Cancelled
            );
        } else {
            assert_eq!(
                response.report().compiler().status,
                ResultCategory::SafeReject
            );
            cancel.cancel();
        }
        assert_eq!(ws.finish(&response), Outcome::Cancelled);
        assert!(drain(&mut ws).is_empty());
    }
    let pending = ws.request(MAIN, Verify).unwrap().run(&mut session);
    let mut options = CompileOptions::default();
    options.limits.max_tokens = 1;
    ws.configure(options);
    assert_eq!(ws.finish(&pending), Outcome::Stale);
    // Only the configuration change withdraws the old version.
    assert!(drain(&mut ws)[0].diagnostics.is_empty());
    let failed = ws.request(MAIN, Verify).unwrap().run(&mut session);
    assert_eq!(
        ws.finish(&failed),
        Outcome::Failed(ResultCategory::ResourceLimit)
    );
    assert!(
        failed
            .report()
            .diagnostics()
            .any(|d| d.raw.code == "E-RESOURCE-LIMIT")
    );
    assert!(drain(&mut ws).is_empty());
}

#[test]
fn document_identity_workspace_and_dependency_revisions_gate_publication() {
    let mut ws = Workspace::default();
    let mut session = EditorSession::new();
    ws.open(MAIN, 1, BAD).unwrap();
    ws.open("dep.zil", 1, "").unwrap();
    let initial = ws.snapshot(MAIN).unwrap();
    let pending = ws.request(MAIN, Verify).unwrap().run(&mut session);
    ws.change(
        "dep.zil",
        2,
        &[Edit {
            range: None,
            text: "changed",
        }],
    )
    .unwrap();
    assert_eq!(ws.snapshot(MAIN).unwrap().version(), 1);
    assert_eq!(ws.finish(&pending), Outcome::Stale);
    let old = ws.request(MAIN, Verify).unwrap().run(&mut session);
    ws.close(MAIN).unwrap();
    ws.open(MAIN, 1, OK).unwrap();
    assert_ne!(
        initial.generation(),
        ws.snapshot(MAIN).unwrap().generation()
    );
    let current = ws.request(MAIN, Verify).unwrap().run(&mut session);
    assert_eq!(ws.finish(&current), Outcome::Complete);
    assert_eq!(ws.finish(&old), Outcome::Stale);
    let items = drain(&mut ws);
    assert_eq!(items.len(), 1);
    assert!(items[0].diagnostics.is_empty());
    assert_eq!(
        items[0].generation,
        Some(ws.snapshot(MAIN).unwrap().generation())
    );
    let pending = ws.request(MAIN, Verify).unwrap().run(&mut session);
    ws.invalidate();
    assert_eq!(ws.finish(&pending), Outcome::Stale);
    assert!(drain(&mut ws).is_empty());
}

// All permutations of three completed compiler runs. Hold the replies, not the worker.
#[test]
fn every_reply_order_preserves_the_latest_request() {
    let mut session = EditorSession::new();
    for edit in [false, true] {
        for first in 0..3 {
            for second in (0..3).filter(|&n| n != first) {
                let order = [first, second, 3 - first - second];
                let mut ws = Workspace::default();
                ws.open(MAIN, 1, BAD).unwrap();
                let mut replies = vec![];
                for (i, source) in [BAD, OK, "fn main() -> i32 { true }"]
                    .into_iter()
                    .enumerate()
                {
                    if edit && i > 0 {
                        replace(&mut ws, i as i32 + 1, source);
                    }
                    replies.push(ws.request(MAIN, Verify).unwrap().run(&mut session));
                }
                for index in order {
                    let expected = if index == 2 {
                        Outcome::Complete
                    } else {
                        Outcome::Stale
                    };
                    assert_eq!(
                        ws.finish(&replies[index]),
                        expected,
                        "edit={edit} {order:?} at {index}"
                    );
                    let batch = drain(&mut ws);
                    if index == 2 {
                        let code = if edit {
                            "E-TYPE-MISMATCH"
                        } else {
                            "E-NAME-UNRESOLVED"
                        };
                        assert_eq!(batch.len(), 1);
                        assert_eq!(batch[0].diagnostics[0].raw.code, code);
                    } else {
                        assert!(batch.is_empty(), "edit={edit} {order:?} at {index}");
                    }
                }
            }
        }
    }
}

#[test]
fn matching_counters_do_not_authorize_a_different_workspace() {
    let mut session = EditorSession::new();
    let mut a = Workspace::default();
    let mut b = Workspace::default();
    a.open(MAIN, 1, BAD).unwrap();
    b.open(MAIN, 1, OK).unwrap();
    let left = a.request(MAIN, Verify).unwrap().run(&mut session);
    let right = b.request(MAIN, Verify).unwrap();
    assert_eq!(b.finish(&left), Outcome::Stale);
    assert!(drain(&mut b).is_empty());
    assert_eq!(a.finish(&left), Outcome::Complete);
    let latest = b.request(MAIN, Verify).unwrap();
    assert!(right.cancellation().is_cancelled());
    let skipped = right.run(&mut session);
    assert!(skipped.report().compiler().query_events.is_empty());
    assert_eq!(b.finish(&skipped), Outcome::Stale);
    assert_eq!(b.finish(&latest.run(&mut session)), Outcome::Complete);
}

const SYNTAX: &str = "fn main() -> i32 { let x = ; 1 }";

#[test]
fn unrelated_events_preserve_pending_queued_and_published_parse() {
    let mut session = EditorSession::new();
    let mut ws = Workspace::default();
    ws.open(MAIN, 1, SYNTAX).unwrap();
    let parse = ws.request(MAIN, Parse).unwrap();
    let token = parse.cancellation();
    let verify = ws.request(MAIN, Verify).unwrap();
    ws.open("b", 1, OK).unwrap();
    assert!(!token.is_cancelled());
    assert!(verify.cancellation().is_cancelled());
    let reply = parse.run(&mut session);
    ws.change(
        "b",
        2,
        &[Edit {
            range: None,
            text: BAD,
        }],
    )
    .unwrap();
    ws.close("b").unwrap();
    assert_eq!(ws.finish(&reply), Outcome::Partial);
    ws.open("b", 1, OK).unwrap();
    let batch = drain(&mut ws);
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].path, MAIN);
    assert_eq!(batch[0].diagnostics[0].raw.code, "E-PARSE-EXPRESSION");

    ws.change(
        "b",
        2,
        &[Edit {
            range: None,
            text: SYNTAX,
        }],
    )
    .unwrap();
    let b = ws.request("b", Parse).unwrap().run(&mut session);
    assert_eq!(ws.finish(&b), Outcome::Partial);
    let batch = drain(&mut ws);
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].path, "b");
    ws.close("b").unwrap();
    let batch = drain(&mut ws);
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].path, "b");
    assert!(batch[0].diagnostics.is_empty());
    ws.open("c", 1, OK).unwrap();
    ws.invalidate();
    assert!(drain(&mut ws).is_empty());
    ws.close(MAIN).unwrap();
    let batch = drain(&mut ws);
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].path, MAIN);
    assert!(batch[0].diagnostics.is_empty());
}

#[test]
fn local_parse_expires_on_own_edit_reopen_or_configuration_change() {
    let mut session = EditorSession::new();
    for event in ["edit", "reopen", "configure"] {
        let mut ws = Workspace::default();
        ws.open(MAIN, 1, SYNTAX).unwrap();
        let first = ws.request(MAIN, Parse).unwrap().run(&mut session);
        assert_eq!(ws.finish(&first), Outcome::Partial);
        assert_eq!(drain(&mut ws)[0].diagnostics.len(), 1);
        let request = ws.request(MAIN, Parse).unwrap();
        let token = request.cancellation();
        let late = request.run(&mut session);
        match event {
            "edit" => replace(&mut ws, 2, OK),
            "reopen" => {
                ws.close(MAIN).unwrap();
                ws.open(MAIN, 1, OK).unwrap();
            }
            _ => ws.configure(CompileOptions::default()),
        }
        assert!(token.is_cancelled(), "{event}");
        assert_eq!(ws.finish(&late), Outcome::Stale, "{event}");
        let batch = drain(&mut ws);
        assert_eq!(batch.len(), 1, "{event}");
        assert!(batch[0].diagnostics.is_empty(), "{event}");
    }
}

const IMPORTER: &str = "import model;\nfn main() -> i32 { model.read() }\n";
const OTHER_IMPORTER: &str =
    "import extra;\nimport model;\nfn main() -> i32 { extra.zero() + model.read() }\n";
const BAD_DEP: &str = "pub fn read() -> i32 { true }\n";
const GOOD_DEP: &str = "pub fn read() -> i32 { 1 }\n";

fn disk_project(label: &str) -> (PathBuf, Workspace) {
    let dir = std::env::temp_dir().join(format!("zil-ide-{label}-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    fs::write(
        dir.join("Zil.toml"),
        "[package]\nroot = \"main.zil\"\ntests = [\"other.zil\"]\n",
    )
    .unwrap();
    fs::write(dir.join("other.zil"), OTHER_IMPORTER).unwrap();
    fs::write(dir.join("extra.zil"), "pub fn zero() -> i32 { 0 }").unwrap();
    fs::write(dir.join(MAIN), IMPORTER).unwrap();
    fs::write(dir.join("model.zil"), BAD_DEP).unwrap();
    let options = CompileOptions::default();
    let mut ws = Workspace::default();
    ws.configure(CompileOptions {
        project: Some(Arc::new(
            ProjectManifest::open(&dir, &options.limits).unwrap(),
        )),
        ..options
    });
    ws.open(dir.join(MAIN).to_str().unwrap(), 1, IMPORTER)
        .unwrap();
    (dir, ws)
}

#[test]
fn disk_project_routes_primary_spans_and_withdraws_the_previous_file() {
    use zil_ide::Unlocated;
    let (dir, mut ws) = disk_project("origins");
    let mut session = EditorSession::new();
    let main = dir.join(MAIN);
    let model = dir.join("model.zil");
    let entry = main.to_str().unwrap();
    let dep = model.to_str().unwrap();
    let first = ws.request(entry, Verify).unwrap().run(&mut session);
    let report = first.report().compiler();
    let span = report.diagnostics[0].span.unwrap();
    assert_eq!(report.source_files[&span.file], dep);
    assert_eq!((span.start, span.end), (23, 27));
    // The disk has already changed. An editor cannot reconstruct the checked snapshot.
    fs::write(&model, "pub fn read() -> bool { true }\n").unwrap();
    assert_eq!(ws.finish(&first), Outcome::Partial);
    let batch = drain(&mut ws);
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].path, dep);
    assert_eq!(batch[0].version, None);
    assert_eq!(batch[0].diagnostics[0].raw, report.diagnostics[0]);
    assert_eq!(
        batch[0].diagnostics[0].range,
        Err(Unlocated::SourceUnavailable(Some(dep.into())))
    );

    // A fresh check can discover a change before a filesystem notification arrives.
    let next = ws.request(entry, Verify).unwrap().run(&mut session);
    assert_eq!(ws.finish(&next), Outcome::Complete);
    let batch = drain(&mut ws);
    assert_eq!(batch.len(), 2);
    assert_eq!(batch[0].path, entry);
    assert_eq!(batch[0].diagnostics[0].raw.code, "E-TYPE-MISMATCH");
    assert!(batch[0].diagnostics[0].range.is_ok());
    assert_eq!(batch[1].path, dep);
    assert!(batch[1].diagnostics.is_empty());

    // A single compiler report has a local warning and a dependency error.
    let mixed = "import model;\nfn main() -> i32 { ; model.read() }\n";
    fs::write(&model, BAD_DEP).unwrap();
    ws.change(
        entry,
        2,
        &[Edit {
            range: None,
            text: mixed,
        }],
    )
    .unwrap();
    let both = ws.request(entry, Verify).unwrap().run(&mut session);
    assert_eq!(ws.finish(&both), Outcome::Partial);
    let batch = drain(&mut ws);
    assert_eq!(batch.len(), 2);
    assert_eq!(batch[0].path, entry);
    assert_eq!(batch[0].diagnostics.len(), 1);
    assert!(batch[0].diagnostics[0].raw.is_warning());
    assert!(batch[0].diagnostics[0].range.is_ok());
    assert_eq!(batch[1].path, dep);
    assert_eq!(batch[1].diagnostics.len(), 1);
    assert_eq!(batch[1].diagnostics[0].raw.code, "E-TYPE-MISMATCH");

    let local = ws.request(entry, Parse).unwrap().run(&mut session);
    assert_eq!(ws.finish(&local), Outcome::Partial);
    assert!(drain(&mut ws).is_empty());
    fs::write(&model, GOOD_DEP).unwrap();
    ws.invalidate();
    let fixed = ws.request(entry, Verify).unwrap().run(&mut session);
    assert_eq!(ws.finish(&fixed), Outcome::Complete);
    let batch = drain(&mut ws);
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].path, dep);
    assert!(batch[0].diagnostics.is_empty());
    // An open buffer alone does not establish which dependency bytes the driver read.
    ws.open(dep, 7, GOOD_DEP).unwrap();
    fs::write(&model, BAD_DEP).unwrap();
    let shadowed = ws.request(entry, Verify).unwrap().run(&mut session);
    assert_eq!(ws.finish(&shadowed), Outcome::Partial);
    let batch = drain(&mut ws);
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].path, dep);
    assert_eq!((batch[0].generation, batch[0].version), (None, None));
    assert!(matches!(
        batch[0].diagnostics[0].range,
        Err(Unlocated::SourceUnavailable(_))
    ));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn unassigned_diagnostics_stay_visible_on_the_report() {
    let mut ws = Workspace::default();
    let source = "fn main() -> i32 { var x = 10; let p = x^; x = 11; p.* }";
    ws.open(MAIN, 1, source).unwrap();
    let check = ws
        .request(MAIN, Verify)
        .unwrap()
        .run(&mut EditorSession::new());
    let raw = &check.report().compiler().diagnostics[0];
    let item = check.report().diagnostics().next().unwrap();
    assert_eq!(&item.raw, raw);
    if raw.span.is_none() {
        assert_eq!(item.range, Err(zil_ide::Unlocated::NoSpan));
        assert_eq!(ws.finish(&check), Outcome::Partial);
        assert!(drain(&mut ws).is_empty());
    } else {
        assert_eq!(ws.finish(&check), Outcome::Complete);
        assert_eq!(drain(&mut ws)[0].diagnostics[0].raw, *raw);
    }
}

#[test]
fn full_recheck_retracts_old_entry_and_dependency_errors_without_a_watcher() {
    let (dir, mut ws) = disk_project("unlocated");
    let mut session = EditorSession::new();
    let main = dir.join(MAIN);
    let entry = main.to_str().unwrap();
    let model = dir.join("model.zil");
    let revision = ws.revision();
    for (previous, target) in [("pub fn read() -> bool { true }", &main), (BAD_DEP, &model)] {
        fs::write(&model, previous).unwrap();
        let first = ws.request(entry, Verify).unwrap().run(&mut session);
        ws.finish(&first);
        let before = drain(&mut ws);
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].path, target.to_str().unwrap());
        assert_eq!(before[0].diagnostics[0].raw.code, "E-TYPE-MISMATCH");

        fs::write(
            &model,
            "pub fn read() -> i32 { var x = 10; let p = x^; x = 11; p.* }",
        )
        .unwrap();
        let next = ws.request(entry, Verify).unwrap().run(&mut session);
        assert_eq!(ws.revision(), revision);
        assert_eq!(next.report().compiler().status, ResultCategory::SafeReject);
        let outcome = ws.finish(&next);
        let diagnostics = &next.report().compiler().diagnostics;
        assert!(diagnostics.iter().any(|d| d.code == "E-SAFETY-SOLVE"));
        if diagnostics.iter().any(|d| d.span.is_none()) {
            assert_eq!(outcome, Outcome::Partial);
        }
        let after = drain(&mut ws);
        assert!(
            after.iter().any(|p| p.path == before[0].path
                && p.diagnostics
                    .iter()
                    .all(|d| d.raw.code != "E-TYPE-MISMATCH")),
            "{after:?}"
        );
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn two_reports_share_one_display_until_both_owners_withdraw() {
    let (dir, mut ws) = disk_project("shared");
    let main = dir.join(MAIN);
    let other = dir.join("other.zil");
    let model = dir.join("model.zil");
    let (a, b, dep) = (
        main.to_str().unwrap(),
        other.to_str().unwrap(),
        model.to_str().unwrap(),
    );
    ws.open(b, 1, OTHER_IMPORTER).unwrap();
    let mut session = EditorSession::new();
    for flush_first in [false, true] {
        fs::write(&model, BAD_DEP).unwrap();
        let mut ids = vec![];
        for entry in [b, a] {
            let response = ws.request(entry, Verify).unwrap().run(&mut session);
            let report = response.report().compiler();
            let span = report.diagnostics[0].span.unwrap();
            assert_eq!(report.source_files[&span.file], dep);
            assert_eq!((span.start, span.end), (23, 27));
            ids.push(span.file);
            assert_eq!(ws.finish(&response), Outcome::Partial);
            if flush_first || entry == a {
                let batch = drain(&mut ws);
                if flush_first && entry == a {
                    assert!(
                        batch.is_empty(),
                        "changing the representative must not resend"
                    );
                } else {
                    assert_eq!(batch.len(), 1);
                    assert_eq!(batch[0].path, dep);
                    assert_eq!(batch[0].diagnostics.len(), 1);
                    assert_eq!(batch[0].diagnostics[0].raw.code, "E-TYPE-MISMATCH");
                }
            }
        }
        assert_ne!(ids[0], ids[1]);

        fs::write(&model, GOOD_DEP).unwrap();
        for entry in [a, b] {
            let fixed = ws.request(entry, Verify).unwrap().run(&mut session);
            assert_eq!(ws.finish(&fixed), Outcome::Complete);
            let batch = drain(&mut ws);
            let update = batch.iter().find(|p| p.path == dep);
            if entry == a {
                assert!(update.is_none(), "the other owner still reports the error");
            } else {
                assert!(update.unwrap().diagnostics.is_empty());
            }
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn watcher_preserves_published_errors_but_discards_unsent_results() {
    use zil_ide::DiskChange::{Deleted, Present};

    let (dir, mut ws) = disk_project("watch");
    let mut session = EditorSession::new();
    let entry = dir.join(MAIN);
    let model = dir.join("model.zil");
    let dep = model.to_str().unwrap();
    let mut check = |ws: &mut Workspace| {
        ws.request(entry.to_str().unwrap(), Verify)
            .unwrap()
            .run(&mut session)
    };
    let unrelated = [("unrelated.zil".into(), Present)];
    let initial = check(&mut ws);
    assert_eq!(ws.finish(&initial), Outcome::Partial);
    ws.files_changed(&unrelated);
    assert!(drain(&mut ws).is_empty());

    let visible = check(&mut ws);
    assert_eq!(ws.finish(&visible), Outcome::Partial);
    let batch = drain(&mut ws);
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].path, dep);
    assert_eq!(batch[0].diagnostics[0].raw.code, "E-TYPE-MISMATCH");
    ws.files_changed(&unrelated);
    assert!(drain(&mut ws).is_empty());

    fs::write(&model, GOOD_DEP).unwrap();
    let repair = check(&mut ws);
    assert_eq!(ws.finish(&repair), Outcome::Complete);
    let late = check(&mut ws);
    fs::write(&model, BAD_DEP).unwrap();
    ws.files_changed(&[(dep.into(), Deleted), (dep.into(), Present)]);
    assert_eq!(ws.finish(&late), Outcome::Stale);
    assert!(drain(&mut ws).is_empty());
    let same = check(&mut ws);
    assert_eq!(ws.finish(&same), Outcome::Partial);
    assert!(drain(&mut ws).is_empty());

    ws.files_changed(&[(dep.into(), Deleted)]);
    let cleared = drain(&mut ws);
    assert_eq!(cleared.len(), 1);
    assert_eq!(cleared[0].path, dep);
    assert!(cleared[0].diagnostics.is_empty());
    ws.files_changed(&[(dep.into(), Deleted)]);
    assert!(drain(&mut ws).is_empty());
    fs::remove_dir_all(dir).unwrap();
}
