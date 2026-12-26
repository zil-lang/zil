use std::collections::{BTreeSet, VecDeque};
use std::sync::Arc;
use zil_ide::{Edit, EditError, Position, Workspace};

fn p(line: u32, character: u32) -> Position {
    Position { line, character }
}

#[test]
fn unicode_boundaries_and_multiline_changes() {
    let mut ws = Workspace::default();
    ws.open("a", 1, "中🧪e\u{301}\r\n\r\n尾\n").unwrap();
    let old = ws.snapshot("a").unwrap();
    for (pos, byte) in [
        (p(0, 0), 0),
        (p(0, 1), 3),
        (p(0, 3), 7),
        (p(0, 4), 8),
        (p(0, 5), 10),
        (p(1, 0), 12),
        (p(2, 0), 14),
        (p(2, 1), 17),
        (p(3, 0), 18),
    ] {
        assert_eq!(old.offset(pos), Some(byte));
        assert_eq!(old.position(byte), Some(pos));
    }
    for byte in [1, 4, 6, 9, 11, 13, 19, usize::MAX] {
        assert_eq!(old.position(byte), None);
    }
    for pos in [p(0, 2), p(0, 6), p(1, 1), p(4, 0), p(u32::MAX, u32::MAX)] {
        assert_eq!(old.offset(pos), None);
    }
    ws.change(
        "a",
        5,
        &[
            Edit {
                range: Some(p(0, 1)..p(2, 0)),
                text: "\n🧪",
            },
            Edit {
                range: Some(p(1, 2)..p(1, 3)),
                text: "!",
            },
        ],
    )
    .unwrap();
    let new = ws.snapshot("a").unwrap();
    assert_eq!(new.text(), "中\n🧪!\n");
    assert_eq!(new.position(10), Some(p(2, 0)));
    assert_eq!(new.generation(), old.generation());
    assert_eq!(new.version(), 5);
    assert_eq!(old.version(), 1);
    assert_eq!(old.text(), "中🧪e\u{301}\r\n\r\n尾\n");
}

#[test]
fn rejected_batches_are_atomic_and_reopen_is_a_new_generation() {
    let mut ws = Workspace::default();
    let replace = Edit {
        range: None,
        text: "😀",
    };
    assert_eq!(ws.close("a"), Err(EditError::NotOpen));
    assert_eq!(ws.change("a", 1, &[]), Err(EditError::NotOpen));
    ws.open("a", 2, "original").unwrap();
    let old = ws.snapshot("a").unwrap();
    let revision = ws.revision();
    assert_eq!(ws.open("a", 3, ""), Err(EditError::AlreadyOpen));
    for v in [1, 2] {
        assert_eq!(
            ws.change("a", v, std::slice::from_ref(&replace)),
            Err(EditError::StaleVersion)
        );
    }
    assert_eq!(ws.change("a", 3, &[]), Err(EditError::EmptyBatch));
    for range in [p(0, 0)..p(0, 1), p(0, 2)..p(0, 0), p(0, 3)..p(1, 0)] {
        let invalid = Edit {
            range: Some(range),
            text: "x",
        };
        assert_eq!(
            ws.change("a", 3, &[replace.clone(), invalid]),
            Err(EditError::InvalidRange)
        );
    }
    assert_eq!(ws.revision(), revision);
    assert!(Arc::ptr_eq(&old, &ws.snapshot("a").unwrap()));
    ws.change("a", 3, &[replace]).unwrap();
    assert_eq!(ws.snapshot("a").unwrap().text(), "😀");
    ws.close("a").unwrap();
    assert!(ws.snapshot("a").is_err());
    ws.open("a", 2, "").unwrap();
    assert_ne!(ws.snapshot("a").unwrap().generation(), old.generation());
}

// Independent forward scan for the test oracle, including the EOF position.
fn boundaries(text: &str) -> Vec<(usize, Position)> {
    let mut positions = vec![(0, p(0, 0))];
    let mut cursor = p(0, 0);
    let mut chars = text.char_indices().peekable();
    while let Some((mut i, c)) = chars.next() {
        if c == '\r' || c == '\n' {
            if c == '\r' && chars.next_if(|&(_, n)| n == '\n').is_some() {
                i += 1;
            }
            cursor = p(cursor.line + 1, 0);
        } else {
            cursor.character += c.len_utf16() as u32;
        }
        positions.push((i + c.len_utf8(), cursor));
    }
    positions
}

#[test]
fn bfs_line_index_matches_full_scan_after_every_edit() {
    let mut queue = VecDeque::from([(String::new(), Vec::new())]);
    let mut seen = BTreeSet::from([String::new()]);
    let mut transitions = 0;
    while let Some((before, path)) = queue.pop_front() {
        let points = boundaries(&before);
        for (i, &(start, a)) in points.iter().enumerate() {
            for &(end, b) in &points[i..] {
                for text in ["", "a", "\r", "\n", "\r\n", "🧪", "中\n"] {
                    let mut expected = before.clone();
                    expected.replace_range(start..end, text);
                    let mut trace = path.clone();
                    trace.push(Edit {
                        range: Some(a..b),
                        text,
                    });
                    let mut ws = Workspace::default();
                    ws.open("a", 0, "").unwrap();
                    for (v, edit) in trace.iter().enumerate() {
                        ws.change("a", v as i32 + 1, std::slice::from_ref(edit))
                            .unwrap_or_else(|e| panic!("{trace:?}: {e:?}"));
                    }
                    let actual = ws.snapshot("a").unwrap();
                    assert_eq!(actual.text(), expected, "{trace:?}");
                    for (offset, pos) in boundaries(&expected) {
                        assert_eq!(actual.position(offset), Some(pos), "{trace:?}");
                        assert_eq!(actual.offset(pos), Some(offset), "{trace:?}");
                    }
                    transitions += 1;
                    if trace.len() < 3 && seen.insert(expected.clone()) {
                        queue.push_back((expected, trace));
                    }
                }
            }
        }
    }
    assert!(transitions > 1000);
    eprintln!("{transitions} edits from {} distinct inputs", seen.len());
}

#[cfg(feature = "lsp")]
#[test]
fn lsp_columns_use_each_line_end_but_never_split_surrogates() {
    let mut ws = Workspace::default();
    let path = "sample.zil";
    ws.open(path, 1, "中😀\r\nabc").unwrap();
    let past = Edit {
        range: Some(p(0, 1000)..p(0, 1000)),
        text: "x",
    };
    assert_eq!(
        ws.change(path, 2, std::slice::from_ref(&past)),
        Err(EditError::InvalidRange)
    );
    let middle = Edit {
        range: Some(p(0, 2)..p(0, 2)),
        text: "bad",
    };
    assert_eq!(
        ws.change_lsp(path, 2, &[past.clone(), middle]),
        Err(EditError::InvalidRange)
    );
    assert_eq!(ws.snapshot(path).unwrap().version(), 1);
    assert_eq!(ws.snapshot(path).unwrap().text(), "中😀\r\nabc");
    let remove = Edit {
        range: Some(p(0, 3)..p(0, 1000)),
        text: "y",
    };
    ws.change_lsp(path, 2, &[past, remove]).unwrap();
    assert_eq!(ws.snapshot(path).unwrap().text(), "中😀y\r\nabc");
    let saved = ws.snapshot(path).unwrap();
    let revision = ws.revision();
    for range in [p(2, 0)..p(2, 4), p(0, 1001)..p(0, 1000)] {
        let bad = Edit {
            range: Some(range),
            text: "bad",
        };
        assert_eq!(ws.change_lsp(path, 3, &[bad]), Err(EditError::InvalidRange));
        assert!(Arc::ptr_eq(&saved, &ws.snapshot(path).unwrap()));
        assert_eq!(ws.revision(), revision);
    }
}

#[test]
fn project_requests_pin_overlays_while_disk_and_buffer_generations_advance() {
    use zil_ide::{CheckKind::*, DiskChange, EditorSession, FileInput::*, Outcome};
    let mut ws = Workspace::default();
    let main = "main.zil";
    let dep = "dep.zil";
    ws.open(main, 4, "fn main() -> i32 { 1 }").unwrap();
    let entry = ws.snapshot(main).unwrap();
    let empty = ws.project_snapshot();
    assert!(matches!(empty.input(dep), Disk));
    let outstanding = ws.request_project(main).unwrap();
    let parse = ws.request(main, Parse).unwrap();
    assert!(parse.project().is_none());
    ws.files_changed(&[]);
    assert_eq!(ws.revision(), empty.revision());
    ws.files_changed(&[
        (dep.into(), DiskChange::Present),
        (dep.into(), DiskChange::Deleted),
    ]);
    assert_eq!(ws.revision(), empty.revision() + 1);
    assert!(outstanding.cancellation().is_cancelled());
    assert!(!parse.cancellation().is_cancelled());
    assert!(matches!(ws.project_snapshot().input(dep), Deleted));
    ws.open(dep, 1, "未保存😀").unwrap();
    let req = ws.request_project(main).unwrap();
    let project = req.project().unwrap();
    assert_eq!(req.revision(), project.revision());
    let Buffer(frozen) = project.input(dep) else {
        panic!()
    };
    assert_eq!(project.documents().count(), 2);
    ws.change(
        dep,
        2,
        &[Edit {
            range: None,
            text: "updated",
        }],
    )
    .unwrap();
    ws.close(dep).unwrap();
    assert!(matches!(ws.project_snapshot().input(dep), Deleted));
    ws.files_changed(&[(dep.into(), DiskChange::Present)]);
    assert!(matches!(ws.project_snapshot().input(dep), Disk));
    ws.open(dep, 1, "reopened").unwrap();
    let current = ws.snapshot(dep).unwrap();
    assert_eq!(frozen.text(), "未保存😀");
    assert_eq!(frozen.version(), current.version());
    assert_ne!(frozen.generation(), current.generation());
    assert!(Arc::ptr_eq(&entry, &ws.snapshot(main).unwrap()));
    assert!(matches!(project.input(main), Buffer(d) if std::ptr::eq(d, &*entry)));
    let mut session = EditorSession::new();
    assert_eq!(ws.finish(&req.run(&mut session)), Outcome::Stale);
    assert_eq!(ws.finish(&parse.run(&mut session)), Outcome::Partial);
}
