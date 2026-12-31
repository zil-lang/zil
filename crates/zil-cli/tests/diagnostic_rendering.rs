#![forbid(unsafe_code)]

#[path = "../src/diag_render.rs"]
mod diag_render;

use diag_render::{
    ColorChoice, DiagnosticFormat, RenderOptions, render_diagnostics, render_report,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use zil_base::{
    Diagnostic, DiagnosticEdit, DiagnosticIrLocation, DiagnosticRole, DiagnosticSuggestion, FileId,
    Fingerprint, Phase, ResultCategory, Span, SuggestionApplicability,
};
use zil_driver::{CompileReport, DiskCacheStatus};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "zil-cli-diag-render-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    fn write(&self, name: &str, content: &str) -> PathBuf {
        let path = self.0.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&path, content).expect("write scratch file");
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn make_report(
    status: ResultCategory,
    diagnostics: Vec<Diagnostic>,
    warnings: Vec<Diagnostic>,
    source_files: BTreeMap<FileId, String>,
) -> CompileReport {
    let source_snapshots = source_files
        .iter()
        .filter_map(|(&fid, path)| {
            fs::read_to_string(path)
                .ok()
                .map(|text| (fid, std::sync::Arc::<str>::from(text)))
        })
        .collect();
    CompileReport {
        status,
        phase: Phase::Types,
        diagnostics,
        warnings,
        artifacts: BTreeMap::new(),
        input_fingerprint: Fingerprint::ZERO,
        seconds: 0.0,
        cache_hit: false,
        commands: Vec::new(),
        native_codegen: None,
        disk_cache: DiskCacheStatus::Disabled,
        query_events: Vec::new(),
        verification_runs: 0,
        verification_attempts: 0,
        candidate_rejections: 0,
        deployment_checks: 0,
        full_fallback_rebuilds: 0,
        prover_calls: 0,
        external_solver_invocations: 0,
        reused_typeck_fns: 0,
        total_typeck_fns: 0,
        reused_cert_fns: 0,
        incremental_reuse: Default::default(),
        fallback_reason: None,
        source_files,
        source_snapshots,
        async_capacity_report: None,
        wasm_receipt: None,
    }
}

/// Finds the `(code_after_gutter, caret_line_after_gutter)` pair for a given 1-based line number.
fn find_code_and_underline(rendered: &str, line_num: usize) -> (&str, &str) {
    let lines: Vec<&str> = rendered.lines().collect();
    let needle = format!("{line_num} | ");
    for i in 0..lines.len() {
        if let Some(pos) = lines[i].find(&needle)
            && lines[i][..pos].chars().all(|c| c == ' ')
        {
            let code = &lines[i][pos + needle.len()..];
            let next = lines.get(i + 1).unwrap_or_else(|| {
                panic!("missing underline row after line {line_num}:\n{rendered}")
            });
            let bar = next.find("| ").unwrap_or_else(|| {
                panic!("expected gutter bar on underline row: {next}\n{rendered}")
            });
            let under = &next[bar + 2..];
            return (code, under);
        }
    }
    panic!("could not find rendered source line {line_num} in:\n{rendered}");
}

#[test]
fn human_single_error_warning_suggestions_and_summary_footer() {
    let dir = Scratch::new();
    let src = "fn main() -> i32 {\n    let x = 1;\n    let y: i32^ = x;\n    let z = &x;\n    return 0;\n}\n";
    let path = dir.write("sample.zil", src);
    let path_str = path.to_string_lossy().to_string();

    let x_pos = src.find("= x;").unwrap() + 2;
    let y_pos = src.find("i32^").unwrap();
    let amp_pos = src.find("&x").unwrap();

    let mut err = Diagnostic::error(
        Phase::Types,
        "E-TYPE-MISMATCH",
        Some(Span::new(FileId(0), x_pos, x_pos + 1)),
        "mismatched types",
    )
    .with_expected_found(Some("i32^".into()), Some("i32".into()))
    .with_note("borrows must be explicit in ZIL")
    .with_suggestion(DiagnosticSuggestion {
        id: "insert-shared-borrow".into(),
        message: "borrow `x` explicitly as `x^`".into(),
        applicability: SuggestionApplicability::NeedsConfirmation,
        edits: vec![DiagnosticEdit {
            span: Span::new(FileId(0), x_pos + 1, x_pos + 1),
            replacement: "^".into(),
            expected_text: Some(String::new()),
        }],
    })
    .with_suggestion(DiagnosticSuggestion {
        id: "remove-amp".into(),
        message: "remove legacy `&`".into(),
        applicability: SuggestionApplicability::MachineApplicable,
        edits: vec![DiagnosticEdit {
            span: Span::new(FileId(0), amp_pos, amp_pos + 1),
            replacement: String::new(),
            expected_text: Some("&".into()),
        }],
    });
    err.relate(
        DiagnosticRole::Expected,
        Some(Span::new(FileId(0), y_pos, y_pos + 4)),
        None,
        "expected due to this type annotation",
    );

    let warn = Diagnostic::warning(
        Phase::Types,
        "W-UNUSED",
        Some(Span::new(FileId(0), amp_pos, amp_pos + 2)),
        "unused local `z`",
    )
    .with_suggestion(DiagnosticSuggestion {
        id: "rename-unused".into(),
        message: "prefix with underscore".into(),
        applicability: SuggestionApplicability::MachineApplicable,
        edits: vec![DiagnosticEdit {
            span: Span::new(
                FileId(0),
                src.find("let z").unwrap() + 4,
                src.find("let z").unwrap() + 5,
            ),
            replacement: "_z".into(),
            expected_text: Some("z".into()),
        }],
    });

    let mut files = BTreeMap::new();
    files.insert(FileId(0), path_str.clone());
    let report = make_report(
        ResultCategory::SafeReject,
        vec![err],
        vec![warn],
        files.clone(),
    );

    let out = render_report(&report, &RenderOptions::default());
    assert!(
        out.contains("error[E-TYPE-MISMATCH]: mismatched types"),
        "{out}"
    );
    assert!(out.contains(&format!("  --> {path_str}:3:19")), "{out}");
    assert!(out.contains("^ expected `i32^`, found `i32`"), "{out}");
    assert!(
        out.contains("---- expected due to this type annotation"),
        "{out}"
    );
    assert!(
        out.contains("= note: borrows must be explicit in ZIL"),
        "{out}"
    );
    assert!(
        out.contains("= help: borrow `x` explicitly as `x^`"),
        "{out}"
    );
    assert!(out.contains("3 |     let y: i32^ = x^;"), "{out}");
    assert!(out.contains("= help: remove legacy `&`"), "{out}");
    assert!(out.contains("4 -     let z = &x;"), "{out}");
    assert!(out.contains("4 +     let z = x;"), "{out}");
    assert!(out.contains("warning[W-UNUSED]: unused local `z`"), "{out}");
    assert!(out.contains("4 |     let _z = &x;"), "{out}");
    assert!(out.contains("~~"), "{out}");
    assert!(
        out.contains("error: aborting due to 1 previous error; 1 warning emitted"),
        "{out}"
    );
    assert!(
        !out.contains('\x1b'),
        "no ANSI escapes when color=false: {out}"
    );

    // Warnings-only report emits warning footer, not aborting error footer.
    let warn_only = make_report(
        ResultCategory::Success,
        vec![],
        vec![Diagnostic::warning(
            Phase::Types,
            "W-STYLE",
            None,
            "style note",
        )],
        files,
    );
    let warn_out = render_report(&warn_only, &RenderOptions::default());
    assert!(
        warn_out.contains("warning: 1 warning emitted"),
        "{warn_out}"
    );
    assert!(!warn_out.contains("aborting"), "{warn_out}");

    // Clean report performs zero work and emits empty string even with nonexistent path in source_files.
    let mut missing = BTreeMap::new();
    missing.insert(FileId(0), "/definitely/not/read.zil".into());
    let clean = make_report(ResultCategory::Success, vec![], vec![], missing);
    assert_eq!(render_report(&clean, &RenderOptions::default()), "");
}

#[test]
fn human_cross_file_related_location_renders_triple_colon_block() {
    let dir = Scratch::new();
    let caller_src =
        "import callee;\nfn main() -> i32 {\n    let v = 9;\n    return callee.take(v);\n}\n";
    let callee_src = "pub fn take(p: i32^) -> i32 {\n    return p.*;\n}\n";
    let caller_path = dir.write("caller.zil", caller_src);
    let callee_path = dir.write("callee.zil", callee_src);

    let v_pos = caller_src.find("(v)").unwrap() + 1;
    let p_pos = callee_src.find("p: i32^").unwrap();

    let mut diag = Diagnostic::error(
        Phase::Types,
        "E-TYPE-MISMATCH",
        Some(Span::new(FileId(0), v_pos, v_pos + 1)),
        "expected `i32^`, found `i32`",
    )
    .with_expected_found(Some("i32^".into()), Some("i32".into()));
    diag.relate(
        DiagnosticRole::Expected,
        Some(Span::new(FileId(1), p_pos, p_pos + 7)),
        None,
        "parameter `p` of `take` expects `i32^` here",
    );

    let mut files = BTreeMap::new();
    files.insert(FileId(0), caller_path.to_string_lossy().to_string());
    files.insert(FileId(1), callee_path.to_string_lossy().to_string());
    let report = make_report(ResultCategory::SafeReject, vec![diag], vec![], files);

    let out = render_report(&report, &RenderOptions::default());
    assert!(
        out.contains(&format!("  --> {}:4:24", caller_path.display())),
        "{out}"
    );
    assert!(
        out.contains(&format!("  ::: {}:1:13", callee_path.display())),
        "{out}"
    );
    assert!(
        out.contains("------- parameter `p` of `take` expects `i32^` here"),
        "{out}"
    );
}

#[test]
fn human_multiline_span_inline_and_folded_over_four_lines() {
    let dir = Scratch::new();
    let src = concat!(
        "// header\n",
        "fn short_bad() -> i32 {\n",
        "    let a = 1;\n",
        "    return a;\n",
        "}\n",
        "// separator\n",
        "fn long_bad() -> i32 {\n",
        "    let l1 = 1;\n",
        "    let l2 = 2;\n",
        "    let l3 = 3;\n",
        "    let l4 = 4;\n",
        "    let l5 = 5;\n",
        "    return l5;\n",
        "}\n",
        "// footer\n",
    );
    let path = dir.write("multi.zil", src);
    let mut files = BTreeMap::new();
    files.insert(FileId(0), path.to_string_lossy().to_string());

    // 1. Short 3-line span (lines 2..=4): all 3 lines rendered without `...`.
    let s1 = src.find("fn short_bad").unwrap();
    let e1 = src.find("return a;").unwrap() + "return a;".len();
    let d1 = Diagnostic::error(
        Phase::Types,
        "E-MULTI-SHORT",
        Some(Span::new(FileId(0), s1, e1)),
        "short multi-line span",
    );
    let out1 = render_report(
        &make_report(ResultCategory::SafeReject, vec![d1], vec![], files.clone()),
        &RenderOptions::default(),
    );
    assert!(out1.contains("let a = 1;"), "{out1}");
    assert!(out1.contains("return a;"), "{out1}");
    assert!(
        !out1.contains("\n...\n"),
        "3-line span should not fold:\n{out1}"
    );

    // 2. Long 8-line span (lines 7..=14): folds interior lines with `...`.
    let s2 = src.find("fn long_bad").unwrap();
    let e2 = src.rfind('}').unwrap() + 1;
    let d2 = Diagnostic::error(
        Phase::Types,
        "E-MULTI-LONG",
        Some(Span::new(FileId(0), s2, e2)),
        "long multi-line span",
    );
    let out2 = render_report(
        &make_report(ResultCategory::SafeReject, vec![d2], vec![], files),
        &RenderOptions::default(),
    );
    assert!(out2.contains("fn long_bad() -> i32 {"), "{out2}");
    assert!(
        out2.contains("\n...\n"),
        "expected folded ellipsis:\n{out2}"
    );
    assert!(out2.contains("14 | }"), "{out2}");
    assert!(
        !out2.contains("let l2 = 2;")
            && !out2.contains("let l3 = 3;")
            && !out2.contains("let l4 = 4;"),
        "interior body lines must be omitted when spanning > 4 lines:\n{out2}"
    );
}

#[test]
fn unicode_cjk_emoji_combining_tabs_and_crlf_caret_alignment() {
    let dir = Scratch::new();

    // 1. CJK wide characters: each CJK char occupies 2 display columns.
    let cjk_src = "let 名前 = \"你好世界\"; read(bad_val);\n";
    let cjk_path = dir.write("cjk.zil", cjk_src);
    let bad_start = cjk_src.find("bad_val").unwrap();
    let mut files = BTreeMap::new();
    files.insert(FileId(0), cjk_path.to_string_lossy().to_string());
    let cjk_out = render_report(
        &make_report(
            ResultCategory::SafeReject,
            vec![Diagnostic::error(
                Phase::Types,
                "E-CJK",
                Some(Span::new(FileId(0), bad_start, bad_start + 7)),
                "cjk test",
            )],
            vec![],
            files,
        ),
        &RenderOptions::default(),
    );
    let (_, under) = find_code_and_underline(&cjk_out, 1);
    // Prefix display width: "let " (4) + "名前" (4) + " = \"" (4) + "你好世界" (8) + "\"; read(" (8) = 28.
    let caret_offset = under.find('^').expect("caret present");
    let caret_len = under.chars().filter(|&c| c == '^').count();
    assert_eq!(caret_offset, 28, "CJK caret misaligned:\n{cjk_out}");
    assert_eq!(caret_len, 7, "{cjk_out}");
    // UTF-8 char column is 22 + 1 = 23 ("let " 4 + 2 + 4 + 4 + 8 = 22 chars before bad_val).
    assert!(
        cjk_out.contains(":1:23"),
        "expected 1-based UTF-8 char col 23:\n{cjk_out}"
    );

    // 2. Emoji (simple, skin-tone, ZWJ family, flag, VS16 heart) & combining acute accent.
    let emoji_src = "let s = \"🚀👍🏽👨‍👩‍👧🇯🇵❤️ cafe\u{0301}\"; target;\n";
    let emoji_path = dir.write("emoji.zil", emoji_src);
    let tgt = emoji_src.find("target").unwrap();
    let mut files = BTreeMap::new();
    files.insert(FileId(0), emoji_path.to_string_lossy().to_string());
    let emoji_out = render_report(
        &make_report(
            ResultCategory::SafeReject,
            vec![Diagnostic::error(
                Phase::Types,
                "E-EMOJI",
                Some(Span::new(FileId(0), tgt, tgt + 6)),
                "emoji test",
            )],
            vec![],
            files,
        ),
        &RenderOptions::default(),
    );
    let (_, under) = find_code_and_underline(&emoji_out, 1);
    // Display width:
    // "let s = \"" = 9
    // 🚀(2) + 👍🏽(2) + 👨‍👩‍👧(2) + 🇯🇵(2) + ❤️(2) = 10
    // " cafe\u{0301}" = 1 + 4 + 0 = 5
    // "\"; " = 3
    // Total = 9 + 10 + 5 + 3 = 27!
    assert_eq!(
        under.find('^'),
        Some(27),
        "Emoji/combining caret misaligned:\n{emoji_out}"
    );
    assert_eq!(under.chars().filter(|&c| c == '^').count(), 6);

    // 3. Tabs (4-column tab stops) + CRLF line endings.
    let tab_crlf_src = "fn main() {\r\n\tlet\tx = bad;\r\n}\r\n";
    let tab_path = dir.write("tabs_crlf.zil", tab_crlf_src);
    let bad = tab_crlf_src.find("bad").unwrap();
    let mut files = BTreeMap::new();
    files.insert(FileId(0), tab_path.to_string_lossy().to_string());
    let tab_out = render_report(
        &make_report(
            ResultCategory::SafeReject,
            vec![Diagnostic::error(
                Phase::Types,
                "E-TAB-CRLF",
                Some(Span::new(FileId(0), bad, bad + 3)),
                "tab crlf test",
            )],
            vec![],
            files,
        ),
        &RenderOptions::default(),
    );
    assert!(
        !tab_out.contains('\r'),
        "CRLF \\r must be stripped:\n{tab_out:?}"
    );
    let (code, under) = find_code_and_underline(&tab_out, 2);
    // `\t` (col 0 -> 4 spaces) + `let` (col 4..7) + `\t` (col 7 -> 1 space to col 8) + `x = bad;`
    assert_eq!(code, "    let x = bad;");
    let caret_pos = under.find('^').unwrap();
    assert_eq!(
        &code[caret_pos..caret_pos + 3],
        "bad",
        "tab caret misaligned:\n{tab_out}"
    );
}

#[test]
fn long_line_horizontal_windowing_preserves_caret_alignment() {
    let dir = Scratch::new();

    // Case A: > 200 char ASCII line with target in the middle (both left & right ellipsis).
    let prefix = "a".repeat(110);
    let suffix = "b".repeat(110);
    let mid_line = format!("let {prefix}_target_ident_{suffix} = 1;\n");
    let mid_path = dir.write("long_mid.zil", &mid_line);
    let start = mid_line.find("target_ident").unwrap();
    let mut files = BTreeMap::new();
    files.insert(FileId(0), mid_path.to_string_lossy().to_string());
    let out = render_report(
        &make_report(
            ResultCategory::SafeReject,
            vec![Diagnostic::error(
                Phase::Types,
                "E-LONG-MID",
                Some(Span::new(FileId(0), start, start + "target_ident".len())),
                "long line middle",
            )],
            vec![],
            files,
        ),
        &RenderOptions::default(),
    );
    let (code, under) = find_code_and_underline(&out, 1);
    assert!(
        code.starts_with("...") && code.ends_with("..."),
        "expected dual ellipsis:\n{out}"
    );
    assert!(
        code.len() <= 100,
        "windowed width should stay bounded (got {}):\n{out}",
        code.len()
    );
    let pos = under.find('^').unwrap();
    let len = under.chars().filter(|&c| c == '^').count();
    assert_eq!(
        &code[pos..pos + len],
        "target_ident",
        "middle window caret misaligned:\n{out}"
    );

    // Case B: > 180 char line with target near the end (left ellipsis only).
    let end_line = format!("let {} = final_err;\n", "x".repeat(175));
    let end_path = dir.write("long_end.zil", &end_line);
    let end_start = end_line.find("final_err").unwrap();
    let mut files = BTreeMap::new();
    files.insert(FileId(0), end_path.to_string_lossy().to_string());
    let end_out = render_report(
        &make_report(
            ResultCategory::SafeReject,
            vec![Diagnostic::error(
                Phase::Types,
                "E-LONG-END",
                Some(Span::new(FileId(0), end_start, end_start + 9)),
                "long line end",
            )],
            vec![],
            files,
        ),
        &RenderOptions::default(),
    );
    let (code, under) = find_code_and_underline(&end_out, 1);
    assert!(
        code.starts_with("...") && !code.ends_with("..."),
        "expected left ellipsis only:\n{end_out}"
    );
    let pos = under.find('^').unwrap();
    let len = under.chars().filter(|&c| c == '^').count();
    assert_eq!(
        &code[pos..pos + len],
        "final_err",
        "end window caret misaligned:\n{end_out}"
    );

    // Case C: > 180 char line with CJK wide chars before target in the middle.
    let cjk_long = format!(
        "let msg = \"{}\"; call(oops); // {}\n",
        "汉".repeat(70),
        "z".repeat(80)
    );
    let cjk_long_path = dir.write("long_cjk.zil", &cjk_long);
    let oops_start = cjk_long.find("oops").unwrap();
    let mut files = BTreeMap::new();
    files.insert(FileId(0), cjk_long_path.to_string_lossy().to_string());
    let cjk_out = render_report(
        &make_report(
            ResultCategory::SafeReject,
            vec![Diagnostic::error(
                Phase::Types,
                "E-LONG-CJK",
                Some(Span::new(FileId(0), oops_start, oops_start + 4)),
                "long cjk line",
            )],
            vec![],
            files,
        ),
        &RenderOptions::default(),
    );
    let (code, under) = find_code_and_underline(&cjk_out, 1);
    assert!(
        code.starts_with("...") && code.ends_with("..."),
        "{cjk_out}"
    );
    // Compute exact visual column of `oops` inside `code`: each `汉` is 2 cols, ASCII is 1 col.
    let oops_byte_in_code = code.find("oops").expect("oops visible in window");
    let visual_col_of_oops: usize = code[..oops_byte_in_code]
        .chars()
        .map(|c| if c == '汉' { 2 } else { 1 })
        .sum();
    assert_eq!(
        under.find('^'),
        Some(visual_col_of_oops),
        "long CJK window caret misaligned:\n{cjk_out}"
    );
    assert_eq!(under.chars().filter(|&c| c == '^').count(), 4);
}

#[test]
fn missing_unlocated_and_out_of_bounds_source_fallbacks_never_panic() {
    let dir = Scratch::new();
    // File containing multi-byte UTF-8 ("你好" = 6 bytes) to test mid-char boundary and OOB offsets.
    let small_path = dir.write("small.zil", "你好\n");
    let mut files = BTreeMap::new();
    files.insert(FileId(0), small_path.to_string_lossy().to_string());
    files.insert(
        FileId(1),
        dir.0
            .join("does_not_exist.zil")
            .to_string_lossy()
            .to_string(),
    );

    // 1. Unlocated diagnostic (`span == None`) with IR-only related location, note, and suggestion.
    let mut d_unlocated = Diagnostic::error(Phase::Verify, "E-UNLOC", None, "unlocated failure")
        .with_note("check invariants")
        .with_suggestion(DiagnosticSuggestion {
            id: "manual".into(),
            message: "adjust manifest configuration".into(),
            applicability: SuggestionApplicability::ExplainOnly,
            edits: vec![],
        });
    d_unlocated.relate(
        DiagnosticRole::Contract,
        None,
        Some(DiagnosticIrLocation {
            function: 2,
            block: Some(1),
            instruction: Some(4),
        }),
        "violated postcondition",
    );

    // 2. Missing file on disk.
    let d_missing = Diagnostic::error(
        Phase::Types,
        "E-MISSING-FILE",
        Some(Span::new(FileId(1), 0, 5)),
        "file disappeared",
    )
    .with_note("still report notes");

    // 3. Out-of-bounds byte offset (past EOF) + stale suggestion whose expected_text no longer matches.
    let d_oob = Diagnostic::error(
        Phase::Types,
        "E-OOB",
        Some(Span::new(FileId(0), 500, 510)),
        "stale span past eof",
    )
    .with_suggestion(DiagnosticSuggestion {
        id: "stale-edit".into(),
        message: "stale suggestion message still shown".into(),
        applicability: SuggestionApplicability::NeedsConfirmation,
        edits: vec![DiagnosticEdit {
            span: Span::new(FileId(0), 0, 3),
            replacement: "x".into(),
            expected_text: Some("old_text_mismatch".into()),
        }],
    });

    // 4. Mid-UTF-8 byte boundary (offset 1 splits '你').
    let d_mid_utf8 = Diagnostic::error(
        Phase::Types,
        "E-MID-UTF8",
        Some(Span::new(FileId(0), 1, 2)),
        "mid utf8 span",
    );

    // 5. Inverted span (`start > end`).
    let d_inverted = Diagnostic::error(
        Phase::Types,
        "E-INVERTED",
        Some(Span::new(FileId(0), 6, 3)),
        "inverted span",
    );

    let all = vec![d_unlocated, d_missing, d_oob, d_mid_utf8, d_inverted];
    let human = render_diagnostics(&all, &files, &RenderOptions::default());
    assert!(
        human.contains("error[E-UNLOC]: unlocated failure"),
        "{human}"
    );
    assert!(
        human.contains("function 2, block 1, instruction 4"),
        "{human}"
    );
    assert!(human.contains("= note: check invariants"), "{human}");
    assert!(
        human.contains("= help: adjust manifest configuration"),
        "{human}"
    );
    assert!(
        human.contains("error[E-MISSING-FILE]: file disappeared"),
        "{human}"
    );
    assert!(human.contains("does_not_exist.zil"), "{human}");
    assert!(
        human.contains("error[E-OOB]: stale span past eof"),
        "{human}"
    );
    assert!(
        human.contains("= help: stale suggestion message still shown"),
        "{human}"
    );
    assert!(
        human.contains("error[E-MID-UTF8]: mid utf8 span"),
        "{human}"
    );
    assert!(
        human.contains("error[E-INVERTED]: inverted span"),
        "{human}"
    );
    assert!(
        human.contains("error: aborting due to 5 previous errors"),
        "{human}"
    );

    // Short format also falls back cleanly without panicking.
    let short = render_diagnostics(
        &all,
        &files,
        &RenderOptions {
            format: DiagnosticFormat::Short,
            ..RenderOptions::default()
        },
    );
    assert!(
        short.contains("error[E-UNLOC]: unlocated failure\n"),
        "{short}"
    );
    assert!(
        short.contains("does_not_exist.zil: error[E-MISSING-FILE]: file disappeared\n"),
        "{short}"
    );
    assert!(
        short.contains("small.zil: error[E-OOB]: stale span past eof\n"),
        "{short}"
    );
}

#[test]
fn color_choice_resolution_and_format_parsing() {
    assert_eq!(
        DiagnosticFormat::parse("human"),
        Some(DiagnosticFormat::Human)
    );
    assert_eq!(
        DiagnosticFormat::parse("short"),
        Some(DiagnosticFormat::Short)
    );
    assert_eq!(
        DiagnosticFormat::parse("json"),
        Some(DiagnosticFormat::Json)
    );
    assert_eq!(
        DiagnosticFormat::parse("compact-json"),
        Some(DiagnosticFormat::CompactJson)
    );
    assert_eq!(DiagnosticFormat::parse("xml"), None);
    assert!(!DiagnosticFormat::Human.is_json());
    assert!(!DiagnosticFormat::Short.is_json());
    assert!(DiagnosticFormat::Json.is_json());
    assert!(DiagnosticFormat::CompactJson.is_json());

    assert_eq!(ColorChoice::parse("auto"), Some(ColorChoice::Auto));
    assert_eq!(ColorChoice::parse("always"), Some(ColorChoice::Always));
    assert_eq!(ColorChoice::parse("never"), Some(ColorChoice::Never));
    assert_eq!(ColorChoice::parse("maybe"), None);

    assert!(ColorChoice::Always.resolve_with(false, Some("1"), None));
    assert!(!ColorChoice::Never.resolve_with(true, None, Some("1")));
    assert!(ColorChoice::Auto.resolve_with(true, None, None));
    assert!(!ColorChoice::Auto.resolve_with(false, None, None));
    assert!(!ColorChoice::Auto.resolve_with(true, Some("1"), None));
    assert!(ColorChoice::Auto.resolve_with(true, Some(""), None));
    assert!(ColorChoice::Auto.resolve_with(false, None, Some("1")));
    assert!(!ColorChoice::Auto.resolve_with(false, None, Some("0")));
    assert!(!ColorChoice::Auto.resolve_with(true, Some("1"), Some("1")));
    let _ = ColorChoice::Auto.resolve();
}

#[test]
fn max_diagnostics_truncation_and_context_lines_control() {
    let dir = Scratch::new();
    let src = "line1\nline2\nline3\nline4\nline5\nline6\nline7\n";
    let path = dir.write("ctx.zil", src);
    let mut files = BTreeMap::new();
    files.insert(FileId(0), path.to_string_lossy().to_string());

    let l4 = src.find("line4").unwrap();
    let diag_l4 = Diagnostic::error(
        Phase::Types,
        "E-CTX",
        Some(Span::new(FileId(0), l4, l4 + 5)),
        "error on line 4",
    );

    // context_lines = 0: ONLY line 4.
    let rep_l4 = make_report(
        ResultCategory::SafeReject,
        vec![diag_l4],
        vec![],
        files.clone(),
    );
    let out0 = render_report(
        &rep_l4,
        &RenderOptions {
            context_lines: 0,
            ..RenderOptions::default()
        },
    );
    assert!(out0.contains("4 | line4"), "{out0}");
    assert!(
        !out0.contains("3 | line3") && !out0.contains("5 | line5"),
        "{out0}"
    );

    // context_lines = 2: lines 2..=6.
    let out2 = render_report(
        &rep_l4,
        &RenderOptions {
            context_lines: 2,
            ..RenderOptions::default()
        },
    );
    assert!(out2.contains("2 | line2"), "{out2}");
    assert!(out2.contains("6 | line6"), "{out2}");
    assert!(
        !out2.contains("1 | line1") && !out2.contains("7 | line7"),
        "{out2}"
    );

    // max_diagnostics = 2 on 5 errors.
    let five: Vec<Diagnostic> = (1..=5)
        .map(|i| {
            let needle = format!("line{i}");
            let pos = src.find(&needle).unwrap();
            Diagnostic::error(
                Phase::Types,
                format!("E-N{i}"),
                Some(Span::new(FileId(0), pos, pos + needle.len())),
                format!("error #{i}"),
            )
        })
        .collect();
    let rep_five = make_report(ResultCategory::SafeReject, five, vec![], files.clone());

    let trunc_human = render_report(
        &rep_five,
        &RenderOptions {
            max_diagnostics: Some(2),
            ..RenderOptions::default()
        },
    );
    assert!(
        trunc_human.contains("error[E-N1]: error #1"),
        "{trunc_human}"
    );
    assert!(
        trunc_human.contains("error[E-N2]: error #2"),
        "{trunc_human}"
    );
    assert!(!trunc_human.contains("error[E-N3]"), "{trunc_human}");
    assert!(
        trunc_human
            .contains("... and 3 more diagnostics omitted (pass --max-diagnostics to adjust)"),
        "{trunc_human}"
    );
    assert!(
        trunc_human.contains("error: aborting due to 5 previous errors"),
        "{trunc_human}"
    );

    // Short format also honors max_diagnostics.
    let trunc_short = render_report(
        &rep_five,
        &RenderOptions {
            format: DiagnosticFormat::Short,
            max_diagnostics: Some(1),
            ..RenderOptions::default()
        },
    );
    assert!(
        trunc_short.contains(":1:1: error[E-N1]: error #1\n"),
        "{trunc_short}"
    );
    assert!(!trunc_short.contains("E-N2"), "{trunc_short}");
    assert!(
        trunc_short
            .contains("... and 4 more diagnostics omitted (pass --max-diagnostics to adjust)"),
        "{trunc_short}"
    );
}

// ---------------------------------------------------------------------------
// End-to-end CLI binary tests (`zil`)
// ---------------------------------------------------------------------------

#[test]
fn cli_borrow_mismatch_renders_human_snippet_caret_and_suggestion() {
    let dir = Scratch::new();
    let src = dir.write(
        "borrow.zil",
        "fn read(x: i32^) -> i32 {\n    return x.*;\n}\n\nfn main() -> i32 {\n    let x = 42;\n    return read(x);\n}\n",
    );

    let out = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args(["check", src.to_str().unwrap(), "--color", "never"])
        .output()
        .expect("run zil check");
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        out.stdout.is_empty(),
        "expected empty stdout on human error"
    );

    let stderr = String::from_utf8(out.stderr).expect("utf8 stderr");
    assert!(
        !stderr.contains('\x1b'),
        "no ANSI with --color never:\n{stderr}"
    );
    assert!(stderr.contains("error[E-TYPE-MISMATCH]:"), "{stderr}");
    assert!(
        stderr.contains(&format!("  --> {}:7:17", src.display())),
        "{stderr}"
    );
    assert!(
        stderr.contains("------- parameter `x` of `read` expects `i32^` here"),
        "{stderr}"
    );
    let (code, under) = find_code_and_underline(&stderr, 7);
    let caret_pos = under.find('^').expect("caret under x");
    assert_eq!(
        &code[caret_pos..caret_pos + 1],
        "x",
        "caret must align under `x`:\n{stderr}"
    );
    assert!(stderr.contains("= note:"), "{stderr}");
    assert!(
        stderr.contains("= help: borrow `x` explicitly as `x^`"),
        "{stderr}"
    );
    assert!(stderr.contains("return read(x^);"), "{stderr}");
    assert!(
        stderr.contains("error: aborting due to 1 previous error"),
        "{stderr}"
    );
}

#[test]
fn cli_formats_short_legacy_json_and_compact_json_preserve_exit_codes() {
    let dir = Scratch::new();
    let bad = dir.write(
        "bad.zil",
        "fn read(x: i32^) -> i32 { return x.*; }\nfn main() -> i32 { let x = 1; return read(x); }\n",
    );
    let ok = dir.write("ok.zil", "fn main() -> i32 { return 0; }\n");

    // 1. Short format on failing check.
    let short_out = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args([
            "check",
            bad.to_str().unwrap(),
            "--diagnostic-format",
            "short",
        ])
        .output()
        .expect("run short");
    assert_eq!(short_out.status.code(), Some(1));
    assert!(short_out.stdout.is_empty());
    let short_err = String::from_utf8(short_out.stderr).unwrap();
    let lines: Vec<&str> = short_err.lines().collect();
    assert_eq!(
        lines.len(),
        1,
        "short format should be one concise line:\n{short_err}"
    );
    assert!(
        lines[0].starts_with(&format!("{}:2:43: error[E-TYPE-MISMATCH]:", bad.display())),
        "{short_err}"
    );

    // 2. Legacy `--json` vs `--diagnostic-format json` produce the same full legacy schema.
    let legacy_json = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args(["check", bad.to_str().unwrap(), "--json"])
        .output()
        .expect("run --json");
    let explicit_json = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args([
            "check",
            bad.to_str().unwrap(),
            "--diagnostic-format",
            "json",
        ])
        .output()
        .expect("run --diagnostic-format json");
    assert_eq!(legacy_json.status.code(), Some(1));
    assert_eq!(explicit_json.status.code(), Some(1));
    assert!(legacy_json.stderr.is_empty());
    assert!(explicit_json.stderr.is_empty());
    let j1 = String::from_utf8(legacy_json.stdout).unwrap();
    let j2 = String::from_utf8(explicit_json.stdout).unwrap();
    assert!(
        j1.contains("\"status\":\"SafeReject\"") && j1.contains("\"work_profile\":"),
        "{j1}"
    );
    assert!(
        j2.contains("\"status\":\"SafeReject\"") && j2.contains("\"work_profile\":"),
        "{j2}"
    );

    // 3. `--diagnostic-format compact-json` prints to stdout with identical exit codes.
    let compact_bad = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args([
            "check",
            bad.to_str().unwrap(),
            "--diagnostic-format",
            "compact-json",
        ])
        .output()
        .expect("run compact-json bad");
    assert_eq!(compact_bad.status.code(), Some(1));
    assert!(compact_bad.stderr.is_empty());
    let cj_bad = String::from_utf8(compact_bad.stdout).unwrap();
    assert!(
        cj_bad.starts_with('{') && cj_bad.contains("E-TYPE-MISMATCH"),
        "{cj_bad}"
    );

    let compact_ok = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args([
            "check",
            ok.to_str().unwrap(),
            "--diagnostic-format=compact-json",
        ])
        .output()
        .expect("run compact-json ok");
    assert_eq!(compact_ok.status.code(), Some(0));
    assert!(compact_ok.stderr.is_empty());
    let cj_ok = String::from_utf8(compact_ok.stdout).unwrap();
    assert!(
        cj_ok.starts_with('{') && cj_ok.to_lowercase().contains("success"),
        "{cj_ok}"
    );

    // 4. Clean human check succeeds with empty stderr.
    let human_ok = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args(["check", ok.to_str().unwrap()])
        .output()
        .expect("run human ok");
    assert_eq!(human_ok.status.code(), Some(0));
    assert!(human_ok.stderr.is_empty());
    assert!(
        String::from_utf8(human_ok.stdout)
            .unwrap()
            .contains("verify")
    );

    // 5. Invalid format value returns usage exit code 64.
    let invalid_fmt = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args([
            "check",
            ok.to_str().unwrap(),
            "--diagnostic-format",
            "bogus",
        ])
        .output()
        .expect("run invalid format");
    assert_eq!(invalid_fmt.status.code(), Some(64));
}

#[test]
fn cli_color_always_never_and_no_color_env() {
    let dir = Scratch::new();
    let bad = dir.write("bad.zil", "fn main() -> i32 { return true; }\n");

    // --color always emits ANSI escapes even when piped (non-TTY).
    let always = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args(["check", bad.to_str().unwrap(), "--color", "always"])
        .env("NO_COLOR", "1")
        .output()
        .expect("run --color always");
    assert_eq!(always.status.code(), Some(1));
    let always_err = String::from_utf8(always.stderr).unwrap();
    assert!(
        always_err.contains("\x1b[1;31merror["),
        "expected ANSI color:\n{always_err}"
    );

    // --color never suppresses ANSI escapes even with CLICOLOR_FORCE=1.
    let never = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args(["check", bad.to_str().unwrap(), "--color", "never"])
        .env("CLICOLOR_FORCE", "1")
        .output()
        .expect("run --color never");
    assert_eq!(never.status.code(), Some(1));
    let never_err = String::from_utf8(never.stderr).unwrap();
    assert!(!never_err.contains('\x1b'), "unexpected ANSI:\n{never_err}");

    // --color auto with NO_COLOR=1 suppresses ANSI even if CLICOLOR_FORCE=1.
    let no_color = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args(["check", bad.to_str().unwrap(), "--color", "auto"])
        .env("NO_COLOR", "1")
        .env("CLICOLOR_FORCE", "1")
        .output()
        .expect("run NO_COLOR=1");
    assert_eq!(no_color.status.code(), Some(1));
    let no_color_err = String::from_utf8(no_color.stderr).unwrap();
    assert!(
        !no_color_err.contains('\x1b'),
        "NO_COLOR=1 must disable color:\n{no_color_err}"
    );

    // --color auto with CLICOLOR_FORCE=1 and no NO_COLOR enables ANSI on piped stderr.
    let force = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args(["check", bad.to_str().unwrap(), "--color", "auto"])
        .env_remove("NO_COLOR")
        .env("CLICOLOR_FORCE", "1")
        .output()
        .expect("run CLICOLOR_FORCE=1");
    assert_eq!(force.status.code(), Some(1));
    let force_err = String::from_utf8(force.stderr).unwrap();
    assert!(
        force_err.contains("\x1b[1;31merror["),
        "CLICOLOR_FORCE=1 should enable color:\n{force_err}"
    );
}

#[test]
fn cli_max_diagnostics_context_lines_and_cross_file_related_rendering() {
    let dir = Scratch::new();

    // Multiple type errors in one file to test CLI --max-diagnostics and --context-lines.
    let multi = dir.write(
        "multi_err.zil",
        concat!(
            "fn f1() -> i32 {\n",
            "    let pad_a = 1;\n",
            "    let pad_b = 2;\n",
            "    return true;\n",
            "}\n",
            "fn f2() -> i32 {\n",
            "    return false;\n",
            "}\n",
            "fn main() -> i32 {\n",
            "    return f1() + f2();\n",
            "}\n",
        ),
    );

    let trunc = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args([
            "check",
            multi.to_str().unwrap(),
            "--max-diagnostics",
            "1",
            "--context-lines",
            "0",
            "--color",
            "never",
        ])
        .output()
        .expect("run truncated check");
    assert_eq!(trunc.status.code(), Some(1));
    let trunc_err = String::from_utf8(trunc.stderr).unwrap();
    assert!(
        trunc_err.contains("... and 1 more diagnostic omitted (pass --max-diagnostics to adjust)"),
        "{trunc_err}"
    );
    assert!(
        trunc_err.contains("aborting due to 2 previous errors"),
        "{trunc_err}"
    );
    assert!(
        !trunc_err.contains("let pad_b = 2;"),
        "context-lines=0 must omit neighbors:\n{trunc_err}"
    );

    let ctx2 = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args([
            "check",
            multi.to_str().unwrap(),
            "--max-diagnostics",
            "1",
            "--context-lines",
            "2",
            "--color",
            "never",
        ])
        .output()
        .expect("run context-lines=2 check");
    assert_eq!(ctx2.status.code(), Some(1));
    let ctx2_err = String::from_utf8(ctx2.stderr).unwrap();
    assert!(
        ctx2_err.contains("let pad_a = 1;"),
        "context-lines=2 should include 2 lines above:\n{ctx2_err}"
    );
    assert!(ctx2_err.contains("let pad_b = 2;"), "{ctx2_err}");

    // Cross-file related location via real ZIL project (`Zil.toml` + `zil lock`).
    let proj = dir.0.join("proj");
    fs::create_dir_all(&proj).unwrap();
    dir.write("proj/Zil.toml", "[package]\nroot = \"main.zil\"\n");
    dir.write(
        "proj/helper.zil",
        "pub fn read(x: i32^) -> i32 {\n    return x.*;\n}\n",
    );
    dir.write(
        "proj/main.zil",
        "import helper;\nfn main() -> i32 {\n    let x = 7;\n    return helper.read(x);\n}\n",
    );
    let lock = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args(["lock", proj.to_str().unwrap()])
        .output()
        .expect("run zil lock");
    assert!(lock.status.success(), "{lock:?}");

    let cross = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args(["check", proj.to_str().unwrap(), "--color", "never"])
        .output()
        .expect("run cross-file check");
    assert_eq!(cross.status.code(), Some(1));
    let cross_err = String::from_utf8(cross.stderr).unwrap();
    assert!(
        cross_err.contains("--> ") && cross_err.contains("main.zil:4:"),
        "{cross_err}"
    );
    assert!(
        cross_err.contains("::: ") && cross_err.contains("helper.zil:1:"),
        "{cross_err}"
    );
    assert!(
        cross_err.contains("------- parameter `x` of `helper.read` expects `i32^` here"),
        "{cross_err}"
    );

    // Project error rendering (missing lockfile) via project_errors in human and short mode.
    fs::remove_file(proj.join("Zil.lock")).unwrap();
    let proj_err_human = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args(["check", proj.to_str().unwrap(), "--color", "never"])
        .output()
        .expect("run project error human");
    assert_eq!(proj_err_human.status.code(), Some(1));
    let pe_h = String::from_utf8(proj_err_human.stderr).unwrap();
    assert!(
        pe_h.contains("error[") && pe_h.contains("aborting due to"),
        "{pe_h}"
    );

    let proj_err_short = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args([
            "check",
            proj.to_str().unwrap(),
            "--diagnostic-format",
            "short",
            "--color",
            "never",
        ])
        .output()
        .expect("run project error short");
    assert_eq!(proj_err_short.status.code(), Some(1));
    let pe_s = String::from_utf8(proj_err_short.stderr).unwrap();
    assert!(pe_s.contains("error["), "{pe_s}");
    assert!(!pe_s.contains("aborting due to"), "{pe_s}");
}

#[test]
fn cli_unicode_crlf_and_long_line_end_to_end() {
    let dir = Scratch::new();
    let pad = "a".repeat(150);
    let src = format!(
        "fn main() -> i32 {{\r\n\t// 你好 🚀 {pad}\r\n\tlet {pad}_x = 1;\r\n\tlet v: bool = {pad}_x;\r\n\treturn 0;\r\n}}\r\n"
    );
    let file = dir.write("unicode_long.zil", &src);

    let out = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args(["check", file.to_str().unwrap(), "--color", "never"])
        .output()
        .expect("run unicode long line check");
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        !stderr.contains('\r'),
        "CRLF \\r leaked into output:\n{stderr:?}"
    );
    let (code, under) = find_code_and_underline(&stderr, 4);
    assert!(
        code.contains("..."),
        "long line > 160 chars should window with ellipsis:\n{stderr}"
    );
    let pos = under.find('^').expect("caret present on windowed line");
    assert!(
        pos < code.len(),
        "caret must land inside windowed line:\n{stderr}"
    );
}

#[test]
fn human_and_short_render_immutable_snapshot_after_disk_overwrite_and_delete() {
    let dir = Scratch::new();
    let helper_old = "pub fn read(x: i32^) -> i32 { return x.*; }\n";
    let main_old = "import helper;\npub fn main() -> i32 {\n    let a: i32 = 1;\n    let b = a^;\n    return helper.read(a);\n}\n";
    let main_new = "import helper;\npub fn main() -> i32 {\n    let a: i32 = 1;\n    let b = a^;\n    return helper.read(b);\n}\n";
    assert_eq!(main_old.len(), main_new.len(), "equal-length overwrite");
    let helper_new = "pub fn read(z: bool) -> i32 { return 0; }\n";

    let helper_path = dir.write("helper.zil", helper_old);
    let main_path = dir.write("main.zil", main_old);

    let report = zil_driver::compile_path(
        &main_path,
        &zil_driver::CompileOptions {
            stop_after: zil_driver::Stage::Verify,
            ..zil_driver::CompileOptions::default()
        },
    );
    assert_eq!(report.status, ResultCategory::SafeReject);

    // Mutate BOTH primary (equal-length `a` -> `b`) and dependency on disk after compile.
    fs::write(&main_path, main_new).unwrap();
    fs::write(&helper_path, helper_new).unwrap();

    let human_opts = RenderOptions {
        format: DiagnosticFormat::Human,
        color: false,
        max_diagnostics: None,
        context_lines: 1,
    };
    let human = render_report(&report, &human_opts);
    assert!(
        human.contains("return helper.read(a);"),
        "human snippet must render compiled snapshot `read(a)`, not current disk `read(b)`:\n{human}"
    );
    assert!(
        !human.contains("return helper.read(b);") && !human.contains("read(b^)"),
        "human renderer must never mix new disk bytes with old suggestion:\n{human}"
    );
    assert!(
        human.contains("pub fn read(x: i32^) -> i32"),
        "dependency ::: snippet must render compiled snapshot, not mutated disk file:\n{human}"
    );
    assert!(
        !human.contains("z: bool"),
        "mutated dependency must not leak into rendered diagnostic:\n{human}"
    );

    // Now delete both files from disk completely — rendering must still use immutable snapshot.
    fs::remove_file(&main_path).unwrap();
    fs::remove_file(&helper_path).unwrap();
    let human_after_delete = render_report(&report, &human_opts);
    assert_eq!(
        human, human_after_delete,
        "deleting source files after compile must not alter rendered output"
    );

    let short = render_report(
        &report,
        &RenderOptions {
            format: DiagnosticFormat::Short,
            ..human_opts
        },
    );
    assert!(
        short.contains("main.zil:5:24: error[E-TYPE-MISMATCH]"),
        "short format must preserve exact snapshot line:col after deletion:\n{short}"
    );

    // Clean compile invariant: source_snapshots must remain completely empty.
    let ok_path = dir.write("ok.zil", "pub fn main() -> i32 { return 0; }\n");
    let ok_report = zil_driver::compile_path(&ok_path, &zil_driver::CompileOptions::default());
    assert_eq!(ok_report.status, ResultCategory::Success);
    assert!(
        ok_report.source_snapshots.is_empty(),
        "clean compile must not allocate or retain diagnostic source snapshots"
    );
}

#[test]
fn cli_zil_test_syntax_error_preserves_filename_line_col_and_snippet() {
    let dir = Scratch::new();
    dir.write("Zil.toml", "[package]\nroot = \"bad_test.zil\"\n");
    let bad_src = "pub fn test_broken() -> i32 {\n    let x: i32 = 1\n    return x;\n}\n";
    dir.write("bad_test.zil", bad_src);

    let lock = Command::new(env!("CARGO_BIN_EXE_zil"))
        .current_dir(&dir.0)
        .args(["lock"])
        .output()
        .expect("run zil lock");
    assert_eq!(lock.status.code(), Some(0), "{lock:?}");

    let human = Command::new(env!("CARGO_BIN_EXE_zil"))
        .current_dir(&dir.0)
        .args(["test", "--color", "never"])
        .output()
        .expect("run zil test human");
    assert_eq!(human.status.code(), Some(1));
    let h_err = String::from_utf8(human.stderr).unwrap();
    assert!(
        h_err.contains("bad_test.zil:3:"),
        "zil test human output must include filename and line/col:\n{h_err}"
    );
    assert!(
        h_err.contains("let x: i32 = 1"),
        "zil test human output must include source snippet:\n{h_err}"
    );

    let short = Command::new(env!("CARGO_BIN_EXE_zil"))
        .current_dir(&dir.0)
        .args(["test", "--diagnostic-format", "short", "--color", "never"])
        .output()
        .expect("run zil test short");
    assert_eq!(short.status.code(), Some(1));
    let s_err = String::from_utf8(short.stderr).unwrap();
    assert!(
        s_err.contains("bad_test.zil:3:"),
        "zil test short output must preserve filename and line/col:\n{s_err}"
    );

    let compact = Command::new(env!("CARGO_BIN_EXE_zil"))
        .current_dir(&dir.0)
        .args(["test", "--diagnostic-format", "compact-json"])
        .output()
        .expect("run zil test compact-json");
    assert_eq!(compact.status.code(), Some(1));
    let c_out = String::from_utf8(compact.stdout).unwrap();
    assert!(
        c_out.contains("bad_test.zil") && c_out.contains("\"line\":3"),
        "zil test compact-json must preserve filename, line, and sha256:\n{c_out}"
    );
}

#[test]
fn region_mismatch_renders_conflicting_scopes_provenance_and_help_in_human_and_short() {
    let dir = Scratch::new();
    let src = "\
struct Ui { k: i32 }
struct El<@r> { u: Ui@r }
fn kid(u: Ui@) -> El<@_> { El { u: u } }
fn col<@r, #N: usize>(kids: [El<@r>; N]) -> i32 { i32(N) }
fn main() -> i32 { let u: Ui@ = Ui { k: 1 }@; col([kid(u), kid(u)]) }
";
    let path = dir.write("region_mismatch.zil", src);
    let report = zil_driver::compile_path(&path, &zil_driver::CompileOptions::default());
    assert_eq!(report.status, ResultCategory::SafeReject);

    let human = render_report(
        &report,
        &RenderOptions {
            format: DiagnosticFormat::Human,
            color: false,
            ..RenderOptions::default()
        },
    );
    assert!(
        human.contains("expected `El<@_>`, found `El<@u>`"),
        "human output must show conflicting scope parameters:\n{human}"
    );
    assert!(
        !human.contains("expected `El`, found `El`"),
        "human output must never regress to identical bare `El`:\n{human}"
    );
    assert!(
        human.contains("scope `@u` originates from anonymous scope on parameter `u` here"),
        "human output must show parameter scope provenance:\n{human}"
    );
    assert!(
        human.contains("expected `El<@_>` because of return type"),
        "human output must show return type provenance:\n{human}"
    );
    assert!(
        human.contains("= help:") && human.contains("fn kid<@r>(u: Ui@r) -> El<@r>"),
        "human output must include confirmed explicit-scope signature suggestion:\n{human}"
    );

    let short = render_report(
        &report,
        &RenderOptions {
            format: DiagnosticFormat::Short,
            color: false,
            ..RenderOptions::default()
        },
    );
    assert!(
        short.contains("region_mismatch.zil:3:28: error[E-TYPE-MISMATCH]:")
            && short.contains("expected `El<@_>`, found `El<@u>`"),
        "short output must preserve location and conflicting scope parameters:\n{short}"
    );
}
