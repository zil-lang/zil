use std::fs;
use zil_base::{FileId, ResultCategory};
use zil_driver::{CompileOptions, DiagnosticCoverage, DiagnosticOutcome, SourceOrigin};
use zil_ide::{DiskChange, Edit, EditorSession, Outcome, Publication, Workspace};

const MAIN: &str = "import model; fn main() -> i32 { model.read() }";
const BAD: &str = "pub fn read() -> i32 { /*中😀*/ true }";
const GOOD: &str = "pub fn read() -> i32 { 9 }";

fn take(ws: &mut Workspace) -> Vec<Publication> {
    let mut batch = Vec::new();
    ws.publish(|p| batch.push(p));
    batch
}

#[test]
fn project_shadow_delete_restore_and_late_replies_use_the_compiled_sources() {
    let dir = std::env::temp_dir().join(format!("zil-input-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let entry = dir.join("main.zil");
    let dep = dir.join("model.zil");
    let entry = entry.to_str().unwrap();
    let dep = dep.to_str().unwrap();
    fs::write(dep, GOOD).unwrap();
    let mut ws = Workspace::default();
    let mut session = EditorSession::new();
    ws.open(entry, 1, MAIN).unwrap();
    let check = |ws: &mut Workspace, session: &mut EditorSession| {
        ws.request_project(entry).unwrap().run(session)
    };
    let first = check(&mut ws, &mut session);
    let disk = first.report().project().unwrap();
    assert_eq!(disk.source(FileId(1)).unwrap().origin, SourceOrigin::Disk);
    assert_eq!(ws.finish(&first), Outcome::Complete);
    take(&mut ws);
    ws.files_changed(&[(dep.into(), DiskChange::Deleted)]);
    let missing = check(&mut ws, &mut session);
    let result = missing.report().project().unwrap();
    assert_eq!(result.outcome, DiagnosticOutcome::SemanticReject);
    assert!(
        result
            .probed_missing_paths
            .iter()
            .any(|p| p == std::path::Path::new(dep))
    );
    assert_eq!(ws.finish(&missing), Outcome::Complete);
    assert_eq!(take(&mut ws)[0].path, entry);

    ws.open(dep, 3, BAD).unwrap();
    let late = check(&mut ws, &mut session);
    let src = late.report().project().unwrap().source(FileId(1)).unwrap();
    assert_eq!((src.origin, src.version), (SourceOrigin::Overlay, Some(3)));
    ws.change(
        dep,
        4,
        &[Edit {
            range: None,
            text: GOOD,
        }],
    )
    .unwrap();
    let repaired = check(&mut ws, &mut session);
    assert_eq!(ws.finish(&repaired), Outcome::Complete);
    assert_eq!(ws.finish(&late), Outcome::Stale);
    assert_eq!(&*src.text, BAD);
    assert_eq!(
        late.report()
            .diagnostics()
            .next()
            .unwrap()
            .range
            .unwrap()
            .start
            .character as usize,
        BAD[..BAD.find("true").unwrap()].encode_utf16().count()
    );
    assert!(take(&mut ws).iter().all(|p| p.diagnostics.is_empty()));
    let before_close = check(&mut ws, &mut session);
    ws.close(dep).unwrap();
    ws.files_changed(&[(dep.into(), DiskChange::Present)]);
    ws.open(dep, 4, BAD).unwrap();
    let current = check(&mut ws, &mut session);
    assert_eq!(ws.finish(&current), Outcome::Complete);
    assert_eq!(ws.finish(&before_close), Outcome::Stale);
    let visible = take(&mut ws);
    assert_eq!(visible.len(), 1);
    assert_eq!(
        (visible[0].path.as_str(), visible[0].version),
        (dep, Some(4))
    );
    assert_eq!(visible[0].diagnostics[0].raw.code, "E-TYPE-MISMATCH");
    ws.close(dep).unwrap();
    let restored = check(&mut ws, &mut session);
    assert_eq!(ws.finish(&restored), Outcome::Complete);
    assert!(
        take(&mut ws)
            .iter()
            .any(|p| p.path == dep && p.diagnostics.is_empty())
    );
    assert_eq!(fs::read_to_string(dep).unwrap(), GOOD);
    assert!(!std::path::Path::new(entry).exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cancelled_and_limited_joint_checks_cannot_clear_prior_errors() {
    let dir = std::env::temp_dir().join(format!("zil-joint-limit-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let entry = dir.join("main.zil");
    let dep = dir.join("model.zil");
    let entry = entry.to_str().unwrap();
    fs::write(&dep, BAD).unwrap();
    let mut ws = Workspace::default();
    let mut options = CompileOptions::default();
    const LIMIT: usize = 64 * 1024;
    options.limits.max_source_bytes = LIMIT;
    ws.configure(options);
    ws.open(entry, 1, MAIN).unwrap();
    let mut session = EditorSession::new();
    let first = ws.request_project(entry).unwrap().run(&mut session);
    fs::write(&dep, " ".repeat(LIMIT + 1)).unwrap();
    assert_eq!(ws.finish(&first), Outcome::Complete);
    let prior = take(&mut ws);
    assert_eq!(prior[0].path, dep.to_str().unwrap());
    assert_eq!(prior[0].version, None);
    assert!(prior[0].diagnostics[0].range.is_ok());
    for outcome in [
        Outcome::Cancelled,
        Outcome::Failed(ResultCategory::ResourceLimit),
    ] {
        let req = ws.request_project(entry).unwrap();
        if outcome == Outcome::Cancelled {
            req.cancellation().cancel();
        }
        let reply = req.run(&mut session);
        assert_eq!(
            reply.report().project().unwrap().coverage,
            DiagnosticCoverage::NonCommittable
        );
        assert_eq!(ws.finish(&reply), outcome);
        assert!(take(&mut ws).is_empty());
    }
    fs::write(&dep, GOOD).unwrap();
    let fixed = ws.request_project(entry).unwrap().run(&mut session);
    assert_eq!(ws.finish(&fixed), Outcome::Complete);
    assert!(
        take(&mut ws)
            .iter()
            .any(|p| p.path == prior[0].path && p.diagnostics.is_empty())
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn changed_compiler_snapshot_expires_old_errors_without_a_watcher() {
    let dir = std::env::temp_dir().join(format!("zil-locations-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let entry = dir.join("main.zil");
    let dep = dir.join("model.zil");
    let entry = entry.to_str().unwrap();
    let mut ws = Workspace::default();
    ws.open(entry, 1, MAIN).unwrap();
    let mut session = EditorSession::new();
    for original in [BAD, "pub fn read() -> bool { true }"] {
        fs::write(&dep, original).unwrap();
        let first = ws.request_project(entry).unwrap().run(&mut session);
        assert_eq!(ws.finish(&first), Outcome::Complete);
        let prior = take(&mut ws);
        assert_eq!(prior[0].diagnostics[0].raw.code, "E-TYPE-MISMATCH");
        fs::write(
            &dep,
            "pub fn read() -> i32 { var x = 10; let p = x^; x = 11; p.* }",
        )
        .unwrap();
        let next = ws.request_project(entry).unwrap().run(&mut session);
        let a = first.report().project().unwrap();
        let b = next.report().project().unwrap();
        assert_eq!(a.revision, b.revision);
        assert_ne!(a.snapshot_fingerprint, b.snapshot_fingerprint);
        assert_eq!(b.outcome, DiagnosticOutcome::SemanticReject);
        assert!(!b.diagnostics().is_empty());
        let outcome = ws.finish(&next);
        assert!(matches!(outcome, Outcome::Partial | Outcome::Complete));
        assert!(
            take(&mut ws).iter().any(|p| p.path == prior[0].path
                && p.diagnostics
                    .iter()
                    .all(|d| d.raw.code != "E-TYPE-MISMATCH")),
            "old error survived {:?} with {outcome:?}",
            b.coverage
        );
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn opening_an_unchanged_disk_entry_keeps_dependency_errors_without_accepting_late_checks() {
    let dir = std::env::temp_dir().join(format!("zil-disk-entry-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let entry = dir.join("main.zil");
    let dep = dir.join("model.zil");
    let entry = entry.to_str().unwrap();
    let dep = dep.to_str().unwrap();
    fs::write(entry, MAIN).unwrap();
    fs::write(dep, GOOD).unwrap();
    let mut ws = Workspace::default();
    let mut session = EditorSession::new();
    ws.open(dep, 7, BAD).unwrap();
    for (text, unchanged) in [(MAIN, true), ("fn main() -> i32 { 1 }", false)] {
        let reply = ws.request_project(entry).unwrap().run(&mut session);
        assert_eq!(ws.finish(&reply), Outcome::Complete);
        let visible = take(&mut ws);
        assert_eq!(visible.len(), 1);
        assert_eq!(
            (visible[0].path.as_str(), visible[0].version),
            (dep, Some(7))
        );
        assert_eq!(visible[0].diagnostics[0].raw.code, "E-TYPE-MISMATCH");
        let late = ws.request_project(entry).unwrap().run(&mut session);
        ws.open(entry, 1, text).unwrap();
        assert_eq!(ws.finish(&late), Outcome::Stale);
        let updates = take(&mut ws);
        if unchanged {
            assert!(
                updates.is_empty(),
                "opening identical bytes withdrew a live diagnostic"
            );
        } else {
            assert_eq!(updates.len(), 1);
            assert_eq!(updates[0].path, dep);
            assert!(updates[0].diagnostics.is_empty());
        }
        ws.close(entry).unwrap();
        take(&mut ws);
    }
    assert_eq!(fs::read_to_string(dep).unwrap(), GOOD);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn opening_a_candidate_invalidates_only_checks_that_observed_a_different_input() {
    let dir = std::env::temp_dir().join(format!("zil-candidate-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let entry = dir.join("main.zil");
    let other = dir.join("other.zil");
    let dep = dir.join("model.zil");
    let entry = entry.to_str().unwrap();
    let other = other.to_str().unwrap();
    let dep = dep.to_str().unwrap();
    let wrong_type = "pub fn read() -> bool { true }";
    for (disk, opened) in [
        (None, GOOD),
        (Some(wrong_type), GOOD),
        (Some(wrong_type), wrong_type),
    ] {
        if let Some(text) = disk {
            fs::write(dep, text).unwrap();
        }
        let mut ws = Workspace::default();
        let mut session = EditorSession::new();
        ws.open(entry, 1, MAIN).unwrap();
        ws.open(other, 1, "fn main() -> i32 { false }").unwrap();
        for path in [entry, other] {
            let reply = ws.request_project(path).unwrap().run(&mut session);
            assert_eq!(ws.finish(&reply), Outcome::Complete);
            let batch = take(&mut ws);
            assert_eq!(batch.len(), 1);
            assert_eq!(batch[0].path, path);
            assert!(!batch[0].diagnostics.is_empty());
        }
        let late = ws.request_project(entry).unwrap().run(&mut session);
        ws.open(dep, 7, opened).unwrap();
        assert_eq!(ws.finish(&late), Outcome::Stale);
        let updates = take(&mut ws);
        assert_eq!(updates.len(), usize::from(disk != Some(opened)));
        for update in updates {
            assert_eq!(update.path, entry);
            assert!(update.diagnostics.is_empty());
        }
    }
    fs::remove_dir_all(dir).unwrap();
}
