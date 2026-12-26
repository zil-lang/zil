use std::path::PathBuf;

use zil_base::{FileId, ModuleId, SourceUnit};
use zil_driver::{
    CancellationToken, CompilationSession, CompileOptions, CompletionOptions, CompletionOutcome,
    CompletionTrigger, CompletionUnavailableReason, CompletionVisibility, DiagnosticOutcome,
    OverlayEntry, OverlayInputView, SemanticQueryStatus, SymbolKind,
};

fn split_cursor(template: &str) -> (String, usize) {
    let idx = template
        .find('|')
        .unwrap_or_else(|| panic!("cursor marker `|` missing in:\n{template}"));
    let mut text = String::with_capacity(template.len() - 1);
    text.push_str(&template[..idx]);
    text.push_str(&template[idx + 1..]);
    (text, idx)
}

fn span_slice(text: &str, span: zil_base::Span) -> &str {
    &text[span.start..span.end]
}

fn assert_declarations_valid(
    snapshot: &zil_driver::SemanticQuerySnapshot,
    items: &[zil_driver::CompletionCandidate],
) {
    for item in items {
        assert!(!item.name.is_empty(), "candidate name must be non-empty");
        assert!(
            !item.detail.is_empty(),
            "candidate `{}` detail must be non-empty",
            item.name
        );
        if let Some(loc) = &item.declaration {
            let src = snapshot.source(loc.file).unwrap_or_else(|| {
                panic!(
                    "declaration file {:?} for `{}` missing in snapshot.sources",
                    loc.file, item.name
                )
            });
            assert!(
                src.text
                    .get(loc.selection_span.start..loc.selection_span.end)
                    .is_some(),
                "declaration selection_span {:?} for `{}` not a valid UTF-8 slice",
                loc.selection_span,
                item.name
            );
        }
    }
}

#[test]
fn six_core_completion_scenarios_cover_local_field_mid_token_method_module_and_call_chain() {
    let root = PathBuf::from("/virtual/e8_core_six");
    let main_path = root.join("main.zil");
    let model_path = root.join("model.zil");

    let structs = "\
pub struct Part { pub value: i32, pub fn read(self^) -> i32 { self.value } }\r\n\
pub struct Other { pub vacant: i32, pub fn reset(self^) -> i32 { self.vacant } }\r\n";

    // 1. Local lexical completion (`lo|`) — excludes `loopback` from another function.
    {
        let (src, cursor) = split_cursor(
            "fn other() -> i32 { let loopback = 3; loopback }\r\n\
             fn main() -> i32 { /*中😀*/ let local = 2; lo| }",
        );
        let view = OverlayInputView::memory_only(
            1,
            [(main_path.clone(), OverlayEntry::text(src.clone(), Some(1)))],
        );
        let mut session = CompilationSession::new();
        let out = session.complete_at(
            &main_path,
            &view,
            &main_path,
            cursor,
            &CompletionOptions::invoked(CompileOptions::default()),
        );
        let CompletionOutcome::Ready {
            snapshot, result, ..
        } = out
        else {
            panic!("expected Ready for local completion, got {out:?}");
        };
        assert_declarations_valid(&snapshot, &result.items);
        assert_eq!(span_slice(&src, result.replace_span), "lo");
        assert!(
            result
                .items
                .iter()
                .any(|c| c.name == "local" && c.kind == SymbolKind::Local && c.ty == "i32"),
            "expected local binding `local`, got {:?}",
            result.items
        );
        assert!(
            !result.items.iter().any(|c| c.name == "loopback"),
            "must not leak local from other function: {:?}",
            result.items
        );
        assert_eq!(session.last_semantic_query_stats().verify_runs, 0);
    }

    // 2. Trailing dot field & method completion (`p.|`) with zero-width replace span.
    {
        let (src, cursor) = split_cursor(&format!(
            "{structs}fn main() -> i32 {{ /*中😀*/ let p = Part {{ value: 2 }}; p.| }}"
        ));
        let view = OverlayInputView::memory_only(
            1,
            [(main_path.clone(), OverlayEntry::text(src.clone(), Some(1)))],
        );
        let mut session = CompilationSession::new();
        let out = session.complete_at(
            &main_path,
            &view,
            &main_path,
            cursor,
            &CompletionOptions::after_dot(CompileOptions::default()),
        );
        let CompletionOutcome::Ready {
            snapshot, result, ..
        } = out
        else {
            panic!("expected Ready for p.|, got {out:?}");
        };
        assert_eq!(snapshot.status, SemanticQueryStatus::PartialWithErrors);
        assert_declarations_valid(&snapshot, &result.items);
        assert_eq!(result.replace_span.start, cursor);
        assert_eq!(result.replace_span.end, cursor);
        let names: Vec<(&str, SymbolKind)> = result
            .items
            .iter()
            .map(|c| (c.name.as_str(), c.kind))
            .collect();
        assert_eq!(
            names,
            vec![("value", SymbolKind::Field), ("read", SymbolKind::Method)],
            "expected Part field then method, got {names:?}"
        );
        assert!(!result.items.iter().any(|c| c.name == "vacant"));
        assert!(!result.items.iter().any(|c| c.name == "reset"));
        assert_eq!(session.last_semantic_query_stats().verify_runs, 0);
    }

    // 3. Mid-token member completion (`p.va|x`) replaces full `vax` token while matching prefix `va`.
    {
        let (src, cursor) = split_cursor(&format!(
            "{structs}fn main() -> i32 {{ /*中😀*/ let p = Part {{ value: 2 }}; p.va|x }}"
        ));
        let view = OverlayInputView::memory_only(
            1,
            [(main_path.clone(), OverlayEntry::text(src.clone(), Some(1)))],
        );
        let mut session = CompilationSession::new();
        let out = session.complete_at(
            &main_path,
            &view,
            &main_path,
            cursor,
            &CompletionOptions::invoked(CompileOptions::default()),
        );
        let CompletionOutcome::Ready {
            snapshot, result, ..
        } = out
        else {
            panic!("expected Ready for p.va|x, got {out:?}");
        };
        assert_declarations_valid(&snapshot, &result.items);
        assert_eq!(span_slice(&src, result.replace_span), "vax");
        assert!(
            result
                .items
                .iter()
                .any(|c| c.name == "value" && c.kind == SymbolKind::Field)
        );
        assert!(!result.items.iter().any(|c| c.name == "vacant"));
        assert!(!result.items.iter().any(|c| c.name == "read"));
    }

    // 4. Method call prefix completion (`p.re|()`).
    {
        let (src, cursor) = split_cursor(&format!(
            "{structs}fn main() -> i32 {{ /*中😀*/ let p = Part {{ value: 2 }}; p.re|() }}"
        ));
        let view = OverlayInputView::memory_only(
            1,
            [(main_path.clone(), OverlayEntry::text(src.clone(), Some(1)))],
        );
        let mut session = CompilationSession::new();
        let out = session.complete_at(
            &main_path,
            &view,
            &main_path,
            cursor,
            &CompletionOptions::invoked(CompileOptions::default()),
        );
        let CompletionOutcome::Ready {
            snapshot, result, ..
        } = out
        else {
            panic!("expected Ready for p.re|(), got {out:?}");
        };
        assert_declarations_valid(&snapshot, &result.items);
        assert_eq!(span_slice(&src, result.replace_span), "re");
        assert_eq!(result.items.len(), 1);
        assert_eq!(result.items[0].name, "read");
        assert_eq!(result.items[0].kind, SymbolKind::Method);
        assert!(result.items[0].signature.is_some());
    }

    // 5. Module export completion (`model.re|()`) with visibility filtering (`pub` only).
    {
        let model_src = "fn restricted() -> i32 { 0 }\r\npub fn read() -> i32 { 1 }\r\n";
        let (main_src, cursor) =
            split_cursor("import model;\r\nfn main() -> i32 { /*中😀*/ model.re|() }");
        let view = OverlayInputView::memory_only(
            1,
            [
                (model_path.clone(), OverlayEntry::text(model_src, Some(1))),
                (
                    main_path.clone(),
                    OverlayEntry::text(main_src.clone(), Some(1)),
                ),
            ],
        );
        let mut session = CompilationSession::new();
        let out = session.complete_at(
            &main_path,
            &view,
            &main_path,
            cursor,
            &CompletionOptions::invoked(CompileOptions::default()),
        );
        let CompletionOutcome::Ready {
            snapshot, result, ..
        } = out
        else {
            panic!("expected Ready for model.re|(), got {out:?}");
        };
        assert_declarations_valid(&snapshot, &result.items);
        assert_eq!(span_slice(&main_src, result.replace_span), "re");
        assert_eq!(result.items.len(), 1);
        assert_eq!(result.items[0].name, "read");
        assert_eq!(result.items[0].kind, SymbolKind::Function);
        assert_eq!(result.items[0].visibility, CompletionVisibility::Public);
        let decl = result.items[0]
            .declaration
            .as_ref()
            .expect("declaration for model.read");
        assert_eq!(
            snapshot.source(decl.file).map(|s| s.display_path.as_str()),
            Some(model_path.to_str().unwrap())
        );
    }

    // 6. Chained call trailing dot completion (`make().|`) despite syntax error.
    {
        let (src, cursor) = split_cursor(&format!(
            "{structs}fn make() -> Part {{ Part {{ value: 7 }} }}\r\n\
             fn main() -> i32 {{ make().| }}"
        ));
        let view = OverlayInputView::memory_only(
            1,
            [(main_path.clone(), OverlayEntry::text(src.clone(), Some(1)))],
        );
        let mut session = CompilationSession::new();
        let out = session.complete_at(
            &main_path,
            &view,
            &main_path,
            cursor,
            &CompletionOptions::after_dot(CompileOptions::default()),
        );
        let CompletionOutcome::Ready {
            snapshot, result, ..
        } = out
        else {
            panic!("expected Ready for make().|, got {out:?}");
        };
        assert_eq!(snapshot.status, SemanticQueryStatus::PartialWithErrors);
        assert_declarations_valid(&snapshot, &result.items);
        assert_eq!(result.replace_span.start, cursor);
        assert_eq!(result.replace_span.end, cursor);
        let names: Vec<&str> = result.items.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["value", "read"]);
    }
}

#[test]
fn lexical_shadowing_and_visibility_filter_candidates_accurately() {
    let root = PathBuf::from("/virtual/e8_shadow_vis");
    let main_path = root.join("main.zil");
    let lib_path = root.join("libmod.zil");

    let lib_src = "\
pub struct SecretBox {
    pub open: i32,
    hidden: i32,
    pub fn show(self^) -> i32 { self.open }
    fn secret_fn(self^) -> i32 { self.hidden }
}

pub fn make_box() -> SecretBox {
    SecretBox { open: 1, hidden: 2 }
}

fn internal_helper() -> i32 { 0 }
";

    let (main_src, shadow_cursor) = split_cursor(
        "import libmod;\n\
         fn main(val: i32) -> i32 {\n\
             let bx = libmod.make_box();\n\
             let _k = bx.open;\n\
             {\n\
                 let val = true;\n\
                 let _use = va|;\n\
                 let varied = 9;\n\
                 let _ = varied;\n\
             }\n\
             return val;\n\
         }\n",
    );

    let view = OverlayInputView::memory_only(
        1,
        [
            (lib_path.clone(), OverlayEntry::text(lib_src, Some(1))),
            (
                main_path.clone(),
                OverlayEntry::text(main_src.clone(), Some(1)),
            ),
        ],
    );
    let mut session = CompilationSession::new();

    let out = session.complete_at(
        &main_path,
        &view,
        &main_path,
        shadow_cursor,
        &CompletionOptions::invoked(CompileOptions::default()),
    );
    let CompletionOutcome::Ready {
        snapshot, result, ..
    } = out
    else {
        panic!("expected Ready, got {out:?}");
    };
    assert_declarations_valid(&snapshot, &result.items);
    let val_items: Vec<_> = result.items.iter().filter(|c| c.name == "val").collect();
    assert_eq!(val_items.len(), 1, "shadowed binding must deduplicate");
    assert_eq!(
        val_items[0].ty, "bool",
        "inner `val: bool` must shadow outer `val: i32`"
    );
    assert!(
        !result.items.iter().any(|c| c.name == "varied"),
        "later declaration `varied` must not appear before its binding"
    );

    // Cross-module member completion on `bx.` (valid `bx.open` cursor right after `.`).
    let dot_pos = main_src.find("bx.open").unwrap() + 3;
    let main_fid = snapshot.file_id_for_path(&main_path).unwrap();
    let member_res = snapshot
        .complete_at(main_fid, dot_pos, CompletionTrigger::Invoked, None)
        .expect("complete_at on bx.open");
    let member_names: Vec<&str> = member_res.items.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        member_names,
        vec!["open", "show"],
        "cross-module member completion must exclude private field/method"
    );

    // Module completion on `libmod.` hides `internal_helper`.
    let mod_dot_pos = main_src.find("libmod.make_box").unwrap() + "libmod.".len();
    let mod_res = snapshot
        .complete_at(main_fid, mod_dot_pos, CompletionTrigger::Invoked, None)
        .expect("complete_at on libmod.");
    assert!(mod_res.items.iter().any(|c| c.name == "make_box"));
    assert!(mod_res.items.iter().any(|c| c.name == "SecretBox"));
    assert!(!mod_res.items.iter().any(|c| c.name == "internal_helper"));
}

#[test]
fn generic_struct_and_method_completion_formats_concrete_types() {
    let root = PathBuf::from("/virtual/e8_generic");
    let main_path = root.join("main.zil");

    let (src, cursor) = split_cursor(
        "pub struct Holder<T> {\n\
             pub item: T,\n\
             pub fn peek(self^) -> T { self.item }\n\
         }\n\
         fn main() -> i32 {\n\
             let h: Holder<i32> = Holder { item: 42 };\n\
             h.|\n\
         }\n",
    );

    let view =
        OverlayInputView::memory_only(1, [(main_path.clone(), OverlayEntry::text(src, Some(1)))]);
    let mut session = CompilationSession::new();
    let out = session.complete_at(
        &main_path,
        &view,
        &main_path,
        cursor,
        &CompletionOptions::after_dot(CompileOptions::default()),
    );
    let CompletionOutcome::Ready {
        snapshot, result, ..
    } = out
    else {
        panic!("expected Ready, got {out:?}");
    };
    assert_declarations_valid(&snapshot, &result.items);
    let item = result
        .items
        .iter()
        .find(|c| c.name == "item")
        .expect("generic field `item`");
    assert_eq!(item.ty, "i32", "expected concrete substituted field type");
    let peek = result
        .items
        .iter()
        .find(|c| c.name == "peek")
        .expect("generic method `peek`");
    assert!(
        peek.detail.contains("-> i32"),
        "expected concrete substituted method signature, got `{}`",
        peek.detail
    );
}

#[test]
fn unsaved_dependency_overlay_updates_module_exports_without_disk_writes() {
    let tmp = std::env::temp_dir().join(format!("zil_e8_unsaved_dep_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let main_path = tmp.join("main.zil");
    let model_path = tmp.join("model.zil");

    std::fs::write(&model_path, "pub fn retired() -> i32 { 0 }\n").unwrap();
    let (main_src, cursor) = split_cursor("import model;\nfn main() -> i32 { model.re|() }\n");
    std::fs::write(&main_path, "fn main() -> i32 { 0 }\n").unwrap();

    let view = OverlayInputView::with_disk_fallback(
        2,
        [
            (
                model_path.clone(),
                OverlayEntry::text(
                    "fn restricted() -> i32 { 0 }\npub fn read() -> i32 { 1 }\n",
                    Some(1),
                ),
            ),
            (main_path.clone(), OverlayEntry::text(main_src, Some(2))),
        ],
    );

    let mut session = CompilationSession::new();
    let out = session.complete_at(
        &main_path,
        &view,
        &main_path,
        cursor,
        &CompletionOptions::invoked(CompileOptions::default()),
    );
    let CompletionOutcome::Ready {
        snapshot, result, ..
    } = out
    else {
        panic!("expected Ready, got {out:?}");
    };
    assert_declarations_valid(&snapshot, &result.items);
    let names: Vec<&str> = result.items.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["read"],
        "must reflect unsaved overlay and exclude disk `retired` and private `restricted`"
    );

    assert_eq!(
        std::fs::read_to_string(&model_path).unwrap(),
        "pub fn retired() -> i32 { 0 }\n"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn completion_reuses_cached_snapshot_and_runs_zero_verify() {
    let root = PathBuf::from("/virtual/e8_cache_reuse");
    let main_path = root.join("main.zil");
    let (src, cursor) = split_cursor(
        "pub struct Part { pub value: i32, pub fn read(self^) -> i32 { self.value } }\n\
         fn main() -> i32 { let p = Part { value: 2 }; p.| }\n",
    );
    let view =
        OverlayInputView::memory_only(1, [(main_path.clone(), OverlayEntry::text(src, Some(1)))]);
    let mut session = CompilationSession::new();
    let opts = CompletionOptions::after_dot(CompileOptions::default());

    let first = session.complete_at(&main_path, &view, &main_path, cursor, &opts);
    let CompletionOutcome::Ready {
        reused_snapshot: reused1,
        result: res1,
        ..
    } = first
    else {
        panic!("expected Ready on first completion");
    };
    assert!(!reused1);
    let stats_first = session.last_semantic_query_stats();
    assert_eq!(stats_first.verify_runs, 0);

    let second = session.complete_at(&main_path, &view, &main_path, cursor, &opts);
    let CompletionOutcome::Ready {
        reused_snapshot: reused2,
        result: res2,
        ..
    } = second
    else {
        panic!("expected Ready on second completion");
    };
    assert!(reused2, "repeat completion must reuse cached snapshot");
    assert_eq!(res1, res2);
    let stats_second = session.last_semantic_query_stats();
    assert_eq!(stats_second.verify_runs, 0);
    assert_eq!(stats_second.typeck_runs, 0);
    assert_eq!(stats_second.index_builds, 0);
    assert_eq!(stats_second.cache_hits, 1);
}

#[test]
fn completion_enforces_cancellation_resource_limits_truncation_and_unavailable() {
    let root = PathBuf::from("/virtual/e8_outcomes");
    let main_path = root.join("main.zil");
    let outside_path = root.join("unreferenced.zil");
    let (src, cursor) = split_cursor(
        "pub struct Part { pub alpha: i32, pub beta: i32, pub gamma: i32 }\n\
         fn main() -> i32 { let p = Part { alpha: 1, beta: 2, gamma: 3 }; p.| }\n",
    );
    let view = OverlayInputView::memory_only(
        1,
        [(main_path.clone(), OverlayEntry::text(src.clone(), Some(1)))],
    );
    let mut session = CompilationSession::new();

    // 1. Pre-cancelled token returns Cancelled cleanly.
    let cancel = CancellationToken::new();
    cancel.cancel();
    let mut cancel_opts = CompletionOptions::after_dot(CompileOptions::default());
    cancel_opts.compile.cancellation = cancel;
    assert!(matches!(
        session.complete_at(&main_path, &view, &main_path, cursor, &cancel_opts),
        CompletionOutcome::Cancelled
    ));

    // 2. Resource budget exhaustion returns NonCommittable(ResourceLimit).
    let mut tight = CompletionOptions::after_dot(CompileOptions::default());
    tight.compile.limits.max_tokens = 1;
    match session.complete_at(&main_path, &view, &main_path, cursor, &tight) {
        CompletionOutcome::NonCommittable { outcome, .. } => {
            assert_eq!(outcome, DiagnosticOutcome::ResourceLimit);
        }
        other => panic!("expected NonCommittable(ResourceLimit), got {other:?}"),
    }

    // 3. Truncation sets `is_incomplete = true`.
    let mut capped = CompletionOptions::after_dot(CompileOptions::default());
    capped.max_items = Some(2);
    match session.complete_at(&main_path, &view, &main_path, cursor, &capped) {
        CompletionOutcome::Ready { result, .. } => {
            assert!(result.is_incomplete);
            assert_eq!(result.items.len(), 2);
            let names: Vec<&str> = result.items.iter().map(|c| c.name.as_str()).collect();
            assert_eq!(names, vec!["alpha", "beta"]);
        }
        other => panic!("expected Ready with truncation, got {other:?}"),
    }

    // 4. Unrelated target file returns Unavailable(TargetFileNotInProject).
    match session.complete_at(
        &main_path,
        &view,
        &outside_path,
        0,
        &CompletionOptions::invoked(CompileOptions::default()),
    ) {
        CompletionOutcome::Unavailable { reason, .. } => {
            assert_eq!(reason, CompletionUnavailableReason::TargetFileNotInProject);
        }
        other => panic!("expected Unavailable(TargetFileNotInProject), got {other:?}"),
    }

    // 5. Out-of-bounds offset returns Unavailable(OffsetOutOfBounds).
    match session.complete_at(
        &main_path,
        &view,
        &main_path,
        src.len() + 10,
        &CompletionOptions::invoked(CompileOptions::default()),
    ) {
        CompletionOutcome::Unavailable { reason, .. } => {
            assert_eq!(reason, CompletionUnavailableReason::OffsetOutOfBounds);
        }
        other => panic!("expected Unavailable(OffsetOutOfBounds), got {other:?}"),
    }
}

#[test]
fn incomplete_dot_recovery_preserves_syntax_rejection_and_ordinary_cli_isolation() {
    let root = PathBuf::from("/virtual/e8_isolation");
    let main_path = root.join("main.zil");
    let src =
        "pub struct Part { pub value: i32 }\nfn main() -> i32 { let p = Part { value: 2 }; p. }\n";

    let unit = SourceUnit::new(FileId(0), ModuleId(0), "main.zil", src);
    let plain = zil_syntax::parse_with_limits(&unit, &zil_base::Limits::default());
    assert!(
        plain
            .diagnostics
            .iter()
            .any(|d| d.code == "E-PARSE-IDENTIFIER"),
        "ordinary parse must emit E-PARSE-IDENTIFIER, got: {:?}",
        plain.diagnostics
    );

    let (with_spans, name_spans) =
        zil_syntax::parse_with_limits_and_name_spans(&unit, &zil_base::Limits::default());
    assert_eq!(plain.diagnostics, with_spans.diagnostics);
    assert!(
        name_spans.incomplete_members.is_empty(),
        "formal name_spans parse must never perform incomplete-syntax recovery"
    );

    let (_recovered, recovered_spans) = zil_syntax::parse_with_limits_and_name_spans_for_recovery(
        &unit,
        &zil_base::Limits::default(),
    );
    assert_eq!(recovered_spans.incomplete_members.len(), 1);

    let view =
        OverlayInputView::memory_only(1, [(main_path.clone(), OverlayEntry::text(src, Some(1)))]);
    let mut session = CompilationSession::new();
    let report = session.diagnose(&main_path, &view, &CompileOptions::default());
    assert_eq!(report.outcome, DiagnosticOutcome::SemanticReject);
    assert!(
        report
            .diagnostics()
            .iter()
            .any(|d| d.code == "E-PARSE-IDENTIFIER")
    );
}

#[test]
fn module_trailing_dot_enum_static_self_receiver_and_shifted_fragment_reuse() {
    let root = PathBuf::from("/virtual/e8_edges");
    let main_path = root.join("main.zil");
    let model_path = root.join("model.zil");

    let model_src = "\
pub enum Color { Red, Blue, }
pub struct Boxed {
    pub count: i32,
    pub fn read(self^) -> i32 { self.count }
}
pub fn exported() -> i32 { 1 }
fn private_only() -> i32 { 0 }
";

    // 1. Trailing dot on imported module (`model.|`), static enum (`model.Color.|`),
    //    and `self^` receiver inside method (`self.|`).
    {
        let (main_src, mod_cursor) = split_cursor(
            "import model;\n\
             pub struct LocalS {\n\
                 pub val: i32,\n\
                 pub fn get(self^) -> i32 { self.val }\n\
             }\n\
             fn main() -> i32 { model.| }\n",
        );
        let view = OverlayInputView::memory_only(
            1,
            [
                (model_path.clone(), OverlayEntry::text(model_src, Some(1))),
                (
                    main_path.clone(),
                    OverlayEntry::text(main_src.clone(), Some(1)),
                ),
            ],
        );
        let mut session = CompilationSession::new();
        let out = session.complete_at(
            &main_path,
            &view,
            &main_path,
            mod_cursor,
            &CompletionOptions::after_dot(CompileOptions::default()),
        );
        let CompletionOutcome::Ready {
            snapshot, result, ..
        } = out
        else {
            panic!("expected Ready for model.|, got {out:?}");
        };
        assert_declarations_valid(&snapshot, &result.items);
        assert!(result.items.iter().any(|c| c.name == "exported"));
        assert!(result.items.iter().any(|c| c.name == "Color"));
        assert!(result.items.iter().any(|c| c.name == "Boxed"));
        assert!(!result.items.iter().any(|c| c.name == "private_only"));

        // `self.` inside `LocalS::get(self^)` (auto-deref through `&LocalS`).
        let self_dot = main_src.find("self.val").unwrap() + "self.".len();
        let main_fid = snapshot.file_id_for_path(&main_path).unwrap();
        let self_res = snapshot
            .complete_at(main_fid, self_dot, CompletionTrigger::Invoked, None)
            .expect("complete_at on self.val");
        let self_names: Vec<&str> = self_res.items.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(self_names, vec!["val", "get"]);
    }

    // 2. Static enum completion (`model.Color.|`).
    {
        let (main_src, cursor) = split_cursor(
            "import model;\n\
             fn main() -> i32 { let _c = model.Color.|; 0 }\n",
        );
        let view = OverlayInputView::memory_only(
            1,
            [
                (model_path.clone(), OverlayEntry::text(model_src, Some(1))),
                (main_path.clone(), OverlayEntry::text(main_src, Some(1))),
            ],
        );
        let mut session = CompilationSession::new();
        let out = session.complete_at(
            &main_path,
            &view,
            &main_path,
            cursor,
            &CompletionOptions::after_dot(CompileOptions::default()),
        );
        let CompletionOutcome::Ready {
            snapshot, result, ..
        } = out
        else {
            panic!("expected Ready for model.Color.|, got {out:?}");
        };
        assert_declarations_valid(&snapshot, &result.items);
        let names: Vec<(&str, SymbolKind)> = result
            .items
            .iter()
            .map(|c| (c.name.as_str(), c.kind))
            .collect();
        assert_eq!(
            names,
            vec![
                ("Red", SymbolKind::EnumVariant),
                ("Blue", SymbolKind::EnumVariant)
            ]
        );
    }

    // 3. Shifted fragment reuse: editing an earlier function shifts an unchanged function's
    //    spans while preserving both lexical and member completion at the new offsets.
    {
        let v1 = "\
pub struct Part { pub value: i32, pub fn read(self^) -> i32 { self.value } }
fn first() -> i32 { 1 }
fn stable() -> i32 { let p = Part { value: 9 }; p.value }
fn main() -> i32 { first() + stable() }
";
        let v2 = "\
pub struct Part { pub value: i32, pub fn read(self^) -> i32 { self.value } }
fn first() -> i32 {
    let added_lines = 10;
    added_lines + 1
}
fn stable() -> i32 { let p = Part { value: 9 }; p.value }
fn main() -> i32 { first() + stable() }
";
        let mut session = CompilationSession::new();
        let view1 = OverlayInputView::memory_only(
            1,
            [(main_path.clone(), OverlayEntry::text(v1, Some(1)))],
        );
        let diag1 = session.diagnose(&main_path, &view1, &CompileOptions::default());
        assert_eq!(diag1.outcome, DiagnosticOutcome::Success);

        let view2 = OverlayInputView::memory_only(
            2,
            [(main_path.clone(), OverlayEntry::text(v2, Some(2)))],
        );
        let diag2 = session.diagnose(&main_path, &view2, &CompileOptions::default());
        assert_eq!(diag2.outcome, DiagnosticOutcome::Success);

        let shifted_dot = v2.find("p.value").unwrap() + 2;
        let out = session.complete_at(
            &main_path,
            &view2,
            &main_path,
            shifted_dot,
            &CompletionOptions::invoked(CompileOptions::default()),
        );
        let CompletionOutcome::Ready {
            snapshot,
            reused_snapshot,
            result,
        } = out
        else {
            panic!("expected Ready after shifted edit, got {out:?}");
        };
        assert!(
            reused_snapshot,
            "completion after clean diagnose must reuse shared snapshot"
        );
        assert_declarations_valid(&snapshot, &result.items);
        let names: Vec<&str> = result.items.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["value", "read"]);
        assert_eq!(session.last_semantic_query_stats().verify_runs, 0);
    }

    // 4. Multi-entry declaration origin parity: completing inside a shared dependency
    //    under two different entry points yields identical `(display_path, fingerprint, start, end)`.
    {
        let alpha_path = root.join("alpha.zil");
        let beta_path = root.join("beta.zil");
        let shared_path = root.join("shared.zil");
        let (shared_src, cursor) = split_cursor(
            "pub struct Item { pub score: i32, }\n\
             pub fn calc(it: Item) -> i32 { it.sc| }\n",
        );
        let alpha_src =
            "import shared;\nfn main() -> i32 { shared.calc(shared.Item { score: 1 }) }\n";
        let beta_src = "import shared;\nfn helper() -> i32 { 0 }\nfn main() -> i32 { helper() + shared.calc(shared.Item { score: 2 }) }\n";
        let view = OverlayInputView::memory_only(
            1,
            [
                (shared_path.clone(), OverlayEntry::text(shared_src, Some(1))),
                (alpha_path.clone(), OverlayEntry::text(alpha_src, Some(1))),
                (beta_path.clone(), OverlayEntry::text(beta_src, Some(1))),
            ],
        );
        let mut session = CompilationSession::new();
        let opts = CompletionOptions::invoked(CompileOptions::default());
        let a = session.complete_at(&alpha_path, &view, &shared_path, cursor, &opts);
        let b = session.complete_at(&beta_path, &view, &shared_path, cursor, &opts);
        let (
            CompletionOutcome::Ready {
                snapshot: sa,
                result: ra,
                ..
            },
            CompletionOutcome::Ready {
                snapshot: sb,
                result: rb,
                ..
            },
        ) = (a, b)
        else {
            panic!("expected Ready for both entries");
        };
        assert_eq!(ra.items.len(), 1);
        assert_eq!(rb.items.len(), 1);
        assert_eq!(ra.items[0].name, "score");
        assert_eq!(rb.items[0].name, "score");
        let la = ra.items[0].declaration.as_ref().unwrap();
        let lb = rb.items[0].declaration.as_ref().unwrap();
        let src_a = sa.source(la.file).unwrap();
        let src_b = sb.source(lb.file).unwrap();
        assert_eq!(
            (
                &src_a.display_path,
                src_a.fingerprint,
                la.selection_span.start,
                la.selection_span.end,
            ),
            (
                &src_b.display_path,
                src_b.fingerprint,
                lb.selection_span.start,
                lb.selection_span.end,
            )
        );
    }
}

#[test]
fn lexical_initializer_match_guard_and_closure_scope_bindings() {
    let root = PathBuf::from("/virtual/e8_lexical_scopes");
    let main_path = root.join("main.zil");

    // 1. Initializer cannot see the binding being declared (`let local = lo|;`).
    {
        let (src, cursor) = split_cursor("fn main() -> i32 { let local = lo|; 0 }");
        let view = OverlayInputView::memory_only(
            1,
            [(main_path.clone(), OverlayEntry::text(src, Some(1)))],
        );
        let mut session = CompilationSession::new();
        let CompletionOutcome::Ready { result, .. } = session.complete_at(
            &main_path,
            &view,
            &main_path,
            cursor,
            &CompletionOptions::invoked(CompileOptions::default()),
        ) else {
            panic!("expected Ready");
        };
        assert!(
            !result.items.iter().any(|c| c.name == "local"),
            "binding must not be visible inside its own initializer: {:?}",
            result.items
        );
    }

    // 2. Shadowing initializer sees outer binding (`let local = 2; let local = lo|;`).
    {
        let (src, cursor) =
            split_cursor("fn main() -> i32 { let local = 2; let local = lo|; local }");
        let outer_start = src.find("local = 2").unwrap();
        let view = OverlayInputView::memory_only(
            1,
            [(main_path.clone(), OverlayEntry::text(src, Some(1)))],
        );
        let mut session = CompilationSession::new();
        let CompletionOutcome::Ready {
            snapshot, result, ..
        } = session.complete_at(
            &main_path,
            &view,
            &main_path,
            cursor,
            &CompletionOptions::invoked(CompileOptions::default()),
        )
        else {
            panic!("expected Ready");
        };
        assert_declarations_valid(&snapshot, &result.items);
        let item = result
            .items
            .iter()
            .find(|c| c.name == "local")
            .expect("outer local must remain visible inside shadowing initializer");
        assert_eq!(item.kind, SymbolKind::Local);
        assert_eq!(item.detail, "i32");
        assert_eq!(
            item.declaration.as_ref().map(|d| d.selection_span.start),
            Some(outer_start)
        );
    }

    // 3. Match arm bindings are visible in both the arm guard and arm body, never other arms.
    {
        let (src, guard_cursor) = split_cursor(
            "pub enum Shape { V(i32), Empty, }\n\
             fn main() -> i32 {\n\
                 let x = Shape.V(3);\n\
                 x match { Shape.V(someVal) if some|Val > 0 => someVal, _ => 0 }\n\
             }\n",
        );
        let pat_start = src.find("someVal)").unwrap();
        let other_arm_pos = src.find("_ => 0").unwrap() + 5;
        let view = OverlayInputView::memory_only(
            1,
            [(main_path.clone(), OverlayEntry::text(src, Some(1)))],
        );
        let mut session = CompilationSession::new();
        let CompletionOutcome::Ready {
            snapshot, result, ..
        } = session.complete_at(
            &main_path,
            &view,
            &main_path,
            guard_cursor,
            &CompletionOptions::invoked(CompileOptions::default()),
        )
        else {
            panic!("expected Ready");
        };
        assert_declarations_valid(&snapshot, &result.items);
        let item = result
            .items
            .iter()
            .find(|c| c.name == "someVal")
            .expect("pattern binding must be visible in match guard");
        assert_eq!(item.kind, SymbolKind::Local);
        assert_eq!(item.detail, "i32");
        assert_eq!(
            item.declaration.as_ref().map(|d| d.selection_span.start),
            Some(pat_start)
        );

        let fid = snapshot.file_id_for_path(&main_path).unwrap();
        let other_res = snapshot
            .complete_at(fid, other_arm_pos, CompletionTrigger::Invoked, None)
            .unwrap();
        assert!(
            !other_res.items.iter().any(|c| c.name == "someVal"),
            "match arm binding must not leak into other arms"
        );
    }

    // 4. Closure-local bindings are visible inside the closure body and never leak outside.
    {
        let (src, cursor) = split_cursor(
            "fn main() -> i32 { let fn1 = (name: i32) => { let nested = 2; ne|sted }; fn1(2) }",
        );
        let nested_start = src.find("nested = 2").unwrap();
        let outside_pos = src.find("fn1(2)").unwrap();
        let view = OverlayInputView::memory_only(
            1,
            [(main_path.clone(), OverlayEntry::text(src, Some(1)))],
        );
        let mut session = CompilationSession::new();
        let CompletionOutcome::Ready {
            snapshot, result, ..
        } = session.complete_at(
            &main_path,
            &view,
            &main_path,
            cursor,
            &CompletionOptions::invoked(CompileOptions::default()),
        )
        else {
            panic!("expected Ready");
        };
        assert_declarations_valid(&snapshot, &result.items);
        let item = result
            .items
            .iter()
            .find(|c| c.name == "nested")
            .expect("closure local must be visible inside closure body");
        assert_eq!(item.kind, SymbolKind::Local);
        assert_eq!(item.detail, "i32");
        assert_eq!(
            item.declaration.as_ref().map(|d| d.selection_span.start),
            Some(nested_start)
        );

        let fid = snapshot.file_id_for_path(&main_path).unwrap();
        let outside = snapshot
            .complete_at(fid, outside_pos, CompletionTrigger::Invoked, None)
            .unwrap();
        assert!(
            !outside.items.iter().any(|c| c.name == "nested"),
            "closure local must not leak outside closure body"
        );
    }
}

#[test]
fn member_applicability_call_disambiguation_and_enum_projection() {
    let root = PathBuf::from("/virtual/e8_member_rules");
    let main_path = root.join("main.zil");

    // 1. Specialized inherent impl (`impl BoxCell<i32>`) applies only to `BoxCell<i32>`, not `BoxCell<bool>`.
    {
        let (neg_src, neg_cursor) = split_cursor(
            "pub struct BoxCell<T> { pub value: T, }\n\
             impl BoxCell<i32> { pub fn read(self^) -> i32 { self.value } }\n\
             fn use_it(p: BoxCell<bool>) -> i32 { p.re|() }\n\
             fn main() -> i32 { 0 }\n",
        );
        let view = OverlayInputView::memory_only(
            1,
            [(main_path.clone(), OverlayEntry::text(neg_src, Some(1)))],
        );
        let mut session = CompilationSession::new();
        let CompletionOutcome::Ready { result, .. } = session.complete_at(
            &main_path,
            &view,
            &main_path,
            neg_cursor,
            &CompletionOptions::invoked(CompileOptions::default()),
        ) else {
            panic!("expected Ready");
        };
        assert!(
            !result.items.iter().any(|c| c.name == "read"),
            "impl BoxCell<i32> method must not appear on BoxCell<bool>: {:?}",
            result.items
        );

        let (pos_src, pos_cursor) = split_cursor(
            "pub struct BoxCell<T> { pub value: T, }\n\
             impl BoxCell<i32> { pub fn read(self^) -> i32 { self.value } }\n\
             fn use_it(p: BoxCell<i32>) -> i32 { p.re|() }\n\
             fn main() -> i32 { 0 }\n",
        );
        let view = OverlayInputView::memory_only(
            2,
            [(main_path.clone(), OverlayEntry::text(pos_src, Some(2)))],
        );
        let CompletionOutcome::Ready {
            snapshot, result, ..
        } = session.complete_at(
            &main_path,
            &view,
            &main_path,
            pos_cursor,
            &CompletionOptions::invoked(CompileOptions::default()),
        )
        else {
            panic!("expected Ready");
        };
        assert_declarations_valid(&snapshot, &result.items);
        assert!(
            result
                .items
                .iter()
                .any(|c| c.name == "read" && c.kind == SymbolKind::Method),
            "impl BoxCell<i32> method must appear on BoxCell<i32>"
        );
    }

    // 2. Specialized trait impl (`impl Read for BoxCell<i32>`) applies only to `BoxCell<i32>`, not `BoxCell<bool>`.
    {
        let (neg_src, neg_cursor) = split_cursor(
            "pub struct BoxCell<T> { pub value: T, }\n\
             trait Read { fn read(self^) -> i32; }\n\
             impl Read for BoxCell<i32> { fn read(self^) -> i32 { self.value } }\n\
             fn use_it(p: BoxCell<bool>) -> i32 { p.re|() }\n\
             fn main() -> i32 { 0 }\n",
        );
        let view = OverlayInputView::memory_only(
            1,
            [(main_path.clone(), OverlayEntry::text(neg_src, Some(1)))],
        );
        let mut session = CompilationSession::new();
        let CompletionOutcome::Ready { result, .. } = session.complete_at(
            &main_path,
            &view,
            &main_path,
            neg_cursor,
            &CompletionOptions::invoked(CompileOptions::default()),
        ) else {
            panic!("expected Ready");
        };
        assert!(
            !result.items.iter().any(|c| c.name == "read"),
            "impl Read for BoxCell<i32> must not appear on BoxCell<bool>: {:?}",
            result.items
        );

        let (pos_src, pos_cursor) = split_cursor(
            "pub struct BoxCell<T> { pub value: T, }\n\
             trait Read { fn read(self^) -> i32; }\n\
             impl Read for BoxCell<i32> { fn read(self^) -> i32 { self.value } }\n\
             fn use_it(p: BoxCell<i32>) -> i32 { p.re|() }\n\
             fn main() -> i32 { 0 }\n",
        );
        let view = OverlayInputView::memory_only(
            2,
            [(main_path.clone(), OverlayEntry::text(pos_src, Some(2)))],
        );
        let CompletionOutcome::Ready {
            snapshot, result, ..
        } = session.complete_at(
            &main_path,
            &view,
            &main_path,
            pos_cursor,
            &CompletionOptions::invoked(CompileOptions::default()),
        )
        else {
            panic!("expected Ready");
        };
        assert_declarations_valid(&snapshot, &result.items);
        assert!(
            result
                .items
                .iter()
                .any(|c| c.name == "read" && c.kind == SymbolKind::Method),
            "impl Read for BoxCell<i32> must appear on BoxCell<i32>"
        );
    }

    // 3. Same-name field & method: call site `p.va|lue()` returns Method; field site `p.va|lue` returns Field.
    {
        let (call_src, call_cursor) = split_cursor(
            "pub struct Part { pub value: i32, pub fn value(self^) -> i32 { self.value } }\n\
             fn main() -> i32 { let p = Part { value: 3 }; p.va|lue() }\n",
        );
        let method_decl_start = call_src.find("fn value").unwrap() + 3;
        let view = OverlayInputView::memory_only(
            1,
            [(main_path.clone(), OverlayEntry::text(call_src, Some(1)))],
        );
        let mut session = CompilationSession::new();
        let CompletionOutcome::Ready {
            snapshot, result, ..
        } = session.complete_at(
            &main_path,
            &view,
            &main_path,
            call_cursor,
            &CompletionOptions::invoked(CompileOptions::default()),
        )
        else {
            panic!("expected Ready");
        };
        assert_declarations_valid(&snapshot, &result.items);
        let item = result
            .items
            .iter()
            .find(|c| c.name == "value")
            .expect("call position must suggest method `value`");
        assert_eq!(item.kind, SymbolKind::Method);
        assert_eq!(
            item.declaration.as_ref().map(|d| d.selection_span.start),
            Some(method_decl_start)
        );

        let (field_src, field_cursor) = split_cursor(
            "pub struct Part { pub value: i32, pub fn value(self^) -> i32 { self.value } }\n\
             fn main() -> i32 { let p = Part { value: 3 }; p.va|lue }\n",
        );
        let field_decl_start = field_src.find("value: i32").unwrap();
        let view = OverlayInputView::memory_only(
            2,
            [(main_path.clone(), OverlayEntry::text(field_src, Some(2)))],
        );
        let CompletionOutcome::Ready {
            snapshot, result, ..
        } = session.complete_at(
            &main_path,
            &view,
            &main_path,
            field_cursor,
            &CompletionOptions::invoked(CompileOptions::default()),
        )
        else {
            panic!("expected Ready");
        };
        assert_declarations_valid(&snapshot, &result.items);
        let item = result
            .items
            .iter()
            .find(|c| c.name == "value")
            .expect("field position must suggest field `value`");
        assert_eq!(item.kind, SymbolKind::Field);
        assert_eq!(
            item.declaration.as_ref().map(|d| d.selection_span.start),
            Some(field_decl_start)
        );
    }

    // 4. Enum postfix projection forbids record variants (`c.|` omits `Red { tint }`, keeps `Blue`),
    //    while static construction (`Color.|`) keeps all variants including record variants.
    {
        let (val_src, val_cursor) = split_cursor(
            "pub enum Color { Red { tint: i32 }, Blue, }\n\
             fn main() -> i32 { let c = Color.Blue; let _x = c.|; 0 }\n",
        );
        let view = OverlayInputView::memory_only(
            1,
            [(main_path.clone(), OverlayEntry::text(val_src, Some(1)))],
        );
        let mut session = CompilationSession::new();
        let CompletionOutcome::Ready {
            snapshot, result, ..
        } = session.complete_at(
            &main_path,
            &view,
            &main_path,
            val_cursor,
            &CompletionOptions::after_dot(CompileOptions::default()),
        )
        else {
            panic!("expected Ready");
        };
        assert_declarations_valid(&snapshot, &result.items);
        assert!(
            !result.items.iter().any(|c| c.name == "Red"),
            "record variant must not be suggested for enum value projection: {:?}",
            result.items
        );
        assert!(
            result
                .items
                .iter()
                .any(|c| c.name == "Blue" && c.kind == SymbolKind::EnumVariant)
        );

        let (static_src, static_cursor) = split_cursor(
            "pub enum Color { Red { tint: i32 }, Blue, }\n\
             fn main() -> Color { Color.| }\n",
        );
        let view = OverlayInputView::memory_only(
            2,
            [(main_path.clone(), OverlayEntry::text(static_src, Some(2)))],
        );
        let CompletionOutcome::Ready {
            snapshot, result, ..
        } = session.complete_at(
            &main_path,
            &view,
            &main_path,
            static_cursor,
            &CompletionOptions::after_dot(CompileOptions::default()),
        )
        else {
            panic!("expected Ready");
        };
        assert_declarations_valid(&snapshot, &result.items);
        assert!(
            result
                .items
                .iter()
                .any(|c| c.name == "Red" && c.kind == SymbolKind::EnumVariant),
            "static enum completion must retain record variant `Red`"
        );
        assert!(
            result
                .items
                .iter()
                .any(|c| c.name == "Blue" && c.kind == SymbolKind::EnumVariant)
        );
    }
}

#[test]
fn unknown_member_across_line_comment_and_eof_trailing_dot_recovery() {
    let root = PathBuf::from("/virtual/member_context_and_eof");
    let main_path = root.join("main.zil");

    // 1. Unknown receiver separated by a line comment must stay in member position and never leak locals.
    for (rev, template) in [
        (
            1i32,
            "fn main() -> i32 { let value = 3; missing. // comment\n va| }",
        ),
        (2i32, "fn main() -> i32 { let value = 3; missing.va| }"),
    ] {
        let (src, cursor) = split_cursor(template);
        let view = OverlayInputView::memory_only(
            rev as u64,
            [(main_path.clone(), OverlayEntry::text(src, Some(rev)))],
        );
        let mut session = CompilationSession::new();
        let CompletionOutcome::Ready { result, .. } = session.complete_at(
            &main_path,
            &view,
            &main_path,
            cursor,
            &CompletionOptions::invoked(CompileOptions::default()),
        ) else {
            panic!("expected Ready for unknown member template rev={rev}");
        };
        assert!(
            !result.items.iter().any(|c| c.name == "value"),
            "unknown member context must never suggest lexical local `value` (rev={rev}): {:?}",
            result.items
        );
    }

    // 2. Trailing dot at EOF without closing `}` recovers member completion while preserving exact syntax rejection.
    {
        let (src, cursor) = split_cursor(
            "pub struct Part { pub value: i32, } fn main() -> i32 { let p = Part { value: 3 }; p.|",
        );
        let value_start = src.find("value: i32").unwrap();

        let source_unit = SourceUnit {
            file_id: FileId(1),
            module_id: ModuleId(0),
            path: main_path.to_string_lossy().into_owned(),
            text: src.clone(),
        };
        let plain = zil_syntax::parse_with_limits(&source_unit, &Default::default());
        let (with_spans, _) =
            zil_syntax::parse_with_limits_and_name_spans(&source_unit, &Default::default());
        assert_eq!(
            plain.diagnostics.len(),
            with_spans.diagnostics.len(),
            "EOF recovery must emit the exact same syntax diagnostic count as ordinary parsing"
        );
        assert_eq!(
            plain
                .diagnostics
                .iter()
                .map(|d| (d.code.as_str(), d.span))
                .collect::<Vec<_>>(),
            with_spans
                .diagnostics
                .iter()
                .map(|d| (d.code.as_str(), d.span))
                .collect::<Vec<_>>(),
            "EOF recovery must preserve exact syntax diagnostic codes and spans"
        );
        assert!(
            !plain.diagnostics.is_empty(),
            "EOF trailing dot without closing brace must remain a syntax error"
        );

        let view = OverlayInputView::memory_only(
            3,
            [(main_path.clone(), OverlayEntry::text(src, Some(3)))],
        );
        let mut session = CompilationSession::new();
        let diag = session.diagnose(&main_path, &view, &CompileOptions::default());
        assert_eq!(
            diag.outcome,
            DiagnosticOutcome::SemanticReject,
            "ordinary diagnose must still reject unclosed EOF trailing-dot input"
        );

        let CompletionOutcome::Ready {
            snapshot, result, ..
        } = session.complete_at(
            &main_path,
            &view,
            &main_path,
            cursor,
            &CompletionOptions::after_dot(CompileOptions::default()),
        )
        else {
            panic!("expected Ready for EOF trailing-dot completion");
        };
        assert_eq!(snapshot.status, SemanticQueryStatus::PartialWithErrors);
        assert_declarations_valid(&snapshot, &result.items);
        let item = result
            .items
            .iter()
            .find(|c| c.name == "value")
            .unwrap_or_else(|| panic!("expected `value` field at EOF `p.|`: {:?}", result.items));
        assert_eq!(item.kind, SymbolKind::Field);
        assert_eq!(
            item.declaration.as_ref().map(|d| d.selection_span.start),
            Some(value_start)
        );
    }
}

#[test]
fn generic_static_method_completion_matches_explicit_and_bare_receivers() {
    let root = PathBuf::from("/virtual/generic_static_methods");
    let main_path = root.join("main.zil");

    let cases: &[(&str, &str, bool)] = &[
        (
            "explicit_specialized_match",
            "pub struct Cell<T> { pub value: T, }\n\
             impl Cell<i32> { pub fn make() -> i32 { 7 } }\n\
             fn main() -> i32 { Cell.<i32>.ma|ke() }\n",
            true,
        ),
        (
            "explicit_specialized_mismatch",
            "pub struct Cell<T> { pub value: T, }\n\
             impl Cell<i32> { pub fn make() -> i32 { 7 } }\n\
             fn main() -> i32 { Cell.<bool>.ma|ke() }\n",
            false,
        ),
        (
            "explicit_generic_impl",
            "pub struct Cell<T> { pub value: T, }\n\
             impl<T> Cell<T> { pub fn make(x: T) -> T { x } }\n\
             fn main() -> i32 { Cell.<i32>.ma|ke(2) }\n",
            true,
        ),
        (
            "bare_specialized_impl",
            "pub struct Cell<T> { pub value: T, }\n\
             impl Cell<i32> { pub fn make() -> i32 { 7 } }\n\
             fn main() -> i32 { Cell.ma|ke() }\n",
            true,
        ),
        (
            "bare_generic_impl",
            "pub struct Cell<T> { pub value: T, }\n\
             impl<T> Cell<T> { pub fn make(x: T) -> T { x } }\n\
             fn main() -> i32 { Cell.ma|ke(2) }\n",
            true,
        ),
        (
            "inline_generic_static",
            "pub struct Cell<T> { pub value: T, pub fn make(x: T) -> T { x } }\n\
             fn main() -> i32 { Cell.<i32>.ma|ke(2) }\n",
            true,
        ),
        (
            "type_alias_specialized_match",
            "pub struct Cell<T> { pub value: T, }\n\
             type IntCell = Cell<i32>;\n\
             impl Cell<i32> { pub fn make() -> i32 { 7 } }\n\
             fn main() -> i32 { IntCell.ma|ke() }\n",
            true,
        ),
        (
            "type_alias_specialized_mismatch",
            "pub struct Cell<T> { pub value: T, }\n\
             type BoolCell = Cell<bool>;\n\
             impl Cell<i32> { pub fn make() -> i32 { 7 } }\n\
             fn main() -> i32 { BoolCell.ma|ke() }\n",
            false,
        ),
    ];

    for (idx, &(label, template, expect_make)) in cases.iter().enumerate() {
        let rev = (idx + 1) as i32;
        let (src, cursor) = split_cursor(template);
        let make_start = src.find("fn make").map(|i| i + 3).unwrap();
        let view = OverlayInputView::memory_only(
            rev as u64,
            [(main_path.clone(), OverlayEntry::text(src, Some(rev)))],
        );
        let mut session = CompilationSession::new();
        let CompletionOutcome::Ready {
            snapshot, result, ..
        } = session.complete_at(
            &main_path,
            &view,
            &main_path,
            cursor,
            &CompletionOptions::invoked(CompileOptions::default()),
        )
        else {
            panic!("{label}: expected Ready");
        };
        assert_eq!(session.last_semantic_query_stats().verify_runs, 0);
        assert_declarations_valid(&snapshot, &result.items);
        if expect_make {
            let item = result
                .items
                .iter()
                .find(|c| c.name == "make")
                .unwrap_or_else(|| panic!("{label}: expected `make`, got {:?}", result.items));
            assert_eq!(item.kind, SymbolKind::Method, "{label}");
            assert_eq!(
                item.declaration.as_ref().map(|d| d.selection_span.start),
                Some(make_start),
                "{label}"
            );
        } else {
            assert!(
                !result.items.iter().any(|c| c.name == "make"),
                "{label}: unexpected `make` in {:?}",
                result.items
            );
        }
    }
}

#[test]
fn eof_recovery_isolated_from_formal_diagnostics() {
    let root = PathBuf::from("/virtual/eof_diag_isolation");
    let main_path = root.join("main.zil");
    let dep_path = root.join("dep.zil");
    let opts = CompileOptions::default();

    for (idx, src) in [
        "fn main() -> i32 { 7",
        "fn main() -> i32 { { 7",
        "fn main() -> i32 { let x = 1; x.",
        "fn main() -> i32 { let x = 1; if true { x.",
        "fn main() -> i32 { let x = 1; if true { x",
        "fn main() -> i32 { let x = 1; if true { x } else { x.",
        "fn main() -> i32 { let f = (a: i32) => { a.",
        "fn main() -> i32 { 1 }",
    ]
    .iter()
    .enumerate()
    {
        let rev = (idx + 1) as i32;
        let unit = SourceUnit::new(
            FileId(0),
            ModuleId(0),
            main_path.display().to_string(),
            *src,
        );
        let plain = zil_syntax::parse_with_limits(&unit, &opts.limits);
        let (with_spans, _) = zil_syntax::parse_with_limits_and_name_spans(&unit, &opts.limits);
        let input = OverlayInputView::memory_only(
            rev as u64,
            [(
                main_path.clone(),
                OverlayEntry::text((*src).to_owned(), Some(rev)),
            )],
        );
        let mut session = CompilationSession::new();
        let diag = session.diagnose(&main_path, &input, &opts);
        let project = |d: &zil_base::Diagnostic| (d.code.clone(), d.message.clone(), d.span);
        let plain_diags: Vec<_> = plain.diagnostics.iter().map(project).collect();
        let span_diags: Vec<_> = with_spans.diagnostics.iter().map(project).collect();
        let cached_diags: Vec<_> = diag.report.diagnostics.iter().map(project).collect();
        assert_eq!(
            plain_diags, span_diags,
            "parse_with_limits_and_name_spans diverged for {src:?}"
        );
        assert_eq!(
            plain_diags, cached_diags,
            "resident diagnose diverged for {src:?}"
        );
    }

    // Dependency file edited to unclosed EOF trailing dot:
    // 1. Resident `diagnose` matches plain `parse_with_limits` (no extra E-PARSE-TERMINATOR).
    // 2. Partial semantic snapshot recovery still provides member completion in that dependency.
    let main_src = "import dep;\nfn main() -> i32 { dep.read() }\n";
    let (dep_eof_src, dep_cursor) = split_cursor(
        "pub struct Part { pub value: i32, }\npub fn read() -> i32 { let p = Part { value: 3 }; p.|",
    );
    let dep_closure_eof = "pub fn read() -> i32 { let f = (a: i32) => { a.";
    let dep_unit = SourceUnit::new(
        FileId(1),
        ModuleId(1),
        dep_path.display().to_string(),
        dep_closure_eof,
    );
    let plain_dep = zil_syntax::parse_with_limits(&dep_unit, &opts.limits);
    let view_closure = OverlayInputView::memory_only(
        10,
        [
            (
                main_path.clone(),
                OverlayEntry::text(main_src.to_owned(), Some(1)),
            ),
            (
                dep_path.clone(),
                OverlayEntry::text(dep_closure_eof.to_owned(), Some(2)),
            ),
        ],
    );
    let mut session = CompilationSession::new();
    let diag_dep = session.diagnose(&main_path, &view_closure, &opts);
    let plain_codes: Vec<_> = plain_dep
        .diagnostics
        .iter()
        .map(|d| (d.code.as_str(), d.message.as_str()))
        .collect();
    let cached_codes: Vec<_> = diag_dep
        .report
        .diagnostics
        .iter()
        .map(|d| (d.code.as_str(), d.message.as_str()))
        .collect();
    assert_eq!(
        plain_codes, cached_codes,
        "resident dependency diagnose must match plain parse_with_limits"
    );

    let view_dep_dot = OverlayInputView::memory_only(
        11,
        [
            (
                main_path.clone(),
                OverlayEntry::text(main_src.to_owned(), Some(1)),
            ),
            (dep_path.clone(), OverlayEntry::text(dep_eof_src, Some(3))),
        ],
    );
    let CompletionOutcome::Ready {
        snapshot, result, ..
    } = session.complete_at(
        &main_path,
        &view_dep_dot,
        &dep_path,
        dep_cursor,
        &CompletionOptions::after_dot(opts),
    )
    else {
        panic!("expected Ready for dependency EOF trailing-dot completion");
    };
    assert_eq!(snapshot.status, SemanticQueryStatus::PartialWithErrors);
    assert_declarations_valid(&snapshot, &result.items);
    assert!(
        result
            .items
            .iter()
            .any(|c| c.name == "value" && c.kind == SymbolKind::Field),
        "dependency EOF trailing-dot recovery must still suggest `value`: {:?}",
        result.items
    );
}
