use std::{env, fs, process};
use zil_base::{Diagnostic, FileId, ModuleId, Phase, ResultCategory, SourceUnit};
use zil_driver::{CompileOptions, CompileReport};
use zil_ide::{CheckKind, Edit, EditorSession, Position, Unlocated, Workspace};

const OK: &str = "fn main() -> i32 { 0 }";
const TYPO: &str = "fn main() -> i32 {\r\n    let x = 12;\r\n    /* 中文🧪 */ missing\r\n}\r\n";
const SYNTAX: &str =
    "fn a() -> i32 { let x = ; 1 }\nfn b() -> i32 { let y = ; 3 }\nfn main() -> i32 { a() + b() }";
const TYPES: &str =
    "fn a() -> i32 { true }\nfn b() -> i32 { false }\nfn main() -> i32 { a() + b() }";
const WARNING: &str = "fn main() -> i32 { let x = 1;; x }";
const BORROW: &str = "fn main() -> i32 { var x = 10; let p = x^; x = 11; p.* }";

// With ZIL_IDE_TEST_CLI set, also exercise the built command's JSON and exit status.
// Only the CLI gets a disk copy. The editor receives the unsaved document.
fn compare_cli(exe: &std::ffi::OsStr, text: &str, report: &CompileReport) {
    let dir = env::temp_dir().join(format!("zil-ide-cli-{}", process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("main.zil"), text).unwrap();
    let output = process::Command::new(exe)
        .current_dir(&dir)
        .args(["check", "main.zil", "--json"])
        .output();
    fs::remove_dir_all(dir).unwrap();
    let output = output.unwrap();
    assert_eq!(
        output.status.code(),
        Some(i32::from(report.status != ResultCategory::Success))
    );
    let json = |items: &[Diagnostic]| {
        items
            .iter()
            .map(Diagnostic::to_json)
            .collect::<Vec<_>>()
            .join(",")
    };
    let expected = format!(
        r#""status":"{}","phase":"{}","diagnostics":[{}],"warnings":[{}]"#,
        report.status,
        report.phase,
        json(&report.diagnostics),
        json(&report.warnings)
    );
    let actual = String::from_utf8(output.stdout).unwrap();
    assert!(actual.contains(&expected), "{expected}\n{actual}");
}

#[test]
fn memory_edits_match_cold_driver_and_cli() {
    let mut ws = Workspace::default();
    let mut session = EditorSession::new();
    let options = CompileOptions::default();
    let cli = env::var_os("ZIL_IDE_TEST_CLI");
    ws.open("main.zil", 0, OK).unwrap();
    for (v, (text, code, count)) in [
        (OK, "", 0),
        (TYPO, "E-NAME-UNRESOLVED", 1),
        (OK, "", 0),
        (SYNTAX, "E-PARSE-EXPRESSION", 2),
        (TYPES, "E-TYPE-MISMATCH", 2),
        (WARNING, "W-PARSE-REDUNDANT-SEMICOLON", 1),
        (BORROW, "E-SAFETY-SOLVE", 1),
        (OK, "", 0),
    ]
    .into_iter()
    .enumerate()
    {
        if v > 0 {
            ws.change("main.zil", v as i32, &[Edit { range: None, text }])
                .unwrap();
        }
        let check = session.check_document(
            "main.zil",
            ws.snapshot("main.zil").unwrap(),
            CheckKind::Verify,
            &options,
        );
        let report = check.compiler();
        let source = SourceUnit::new(FileId(0), ModuleId(0), "main.zil", text);
        let cold = zil_driver::compile_source(&source, &options);
        assert_eq!(report.status, cold.status);
        assert_eq!(report.phase, cold.phase);
        assert_eq!(report.diagnostics, cold.diagnostics);
        assert_eq!(report.warnings, cold.warnings);
        assert_eq!(
            (report.prover_calls, report.external_solver_invocations),
            (0, 0)
        );
        if let Some(exe) = &cli {
            compare_cli(exe, text, report);
        }
        let items: Vec<_> = check.diagnostics().collect();
        assert_eq!(items.len(), count);
        for d in &items {
            assert_eq!(d.raw.code, code);
            assert_eq!(d.raw.is_warning(), text == WARNING);
        }
        match text {
            OK => {
                assert_eq!(report.status, ResultCategory::Success);
                assert_eq!(report.verification_runs, 1);
            }
            TYPO => {
                let span = items[0].raw.span.unwrap();
                assert_eq!((span.start, span.end), (58, 65));
                assert_eq!(&text[span.start..span.end], "missing");
                let pos = |character| Position { line: 2, character };
                assert_eq!(items[0].range, Ok(pos(15)..pos(22)));
            }
            SYNTAX | TYPES => {
                let lines = items
                    .iter()
                    .map(|d| d.range.as_ref().unwrap().start.line)
                    .collect::<Vec<_>>();
                assert_eq!(lines, [0, 1]);
            }
            BORROW => {
                assert_eq!(items[0].raw, report.diagnostics[0]);
                if items[0].raw.span.is_none() {
                    assert_eq!(items[0].range, Err(Unlocated::NoSpan));
                }
            }
            _ => {}
        }
    }
    if cli.is_some() {
        eprintln!("8 live CLI JSON comparisons passed");
    }
}

#[test]
fn interactive_parse_reuses_the_driver_without_verification() {
    let mut ws = Workspace::default();
    let mut session = EditorSession::new();
    ws.open("a", 1, TYPES).unwrap();
    for warm in [false, true] {
        let check = session.check_document(
            "a",
            ws.snapshot("a").unwrap(),
            CheckKind::Parse,
            &CompileOptions::default(),
        );
        let report = check.compiler();
        assert_eq!(report.status, ResultCategory::Success);
        assert_eq!(report.phase, Phase::Parse);
        assert_eq!(report.cache_hit, warm);
        assert!(report.query_events.iter().all(|e| e.phase == Phase::Parse));
        assert_eq!(
            (
                report.verification_attempts,
                report.prover_calls,
                report.external_solver_invocations
            ),
            (0, 0, 0)
        );
        assert_eq!(check.diagnostics().count(), 0);
    }
    ws.change(
        "a",
        2,
        &[Edit {
            range: None,
            text: SYNTAX,
        }],
    )
    .unwrap();
    let check = session.check_document(
        "a",
        ws.snapshot("a").unwrap(),
        CheckKind::Parse,
        &CompileOptions::default(),
    );
    assert_eq!(check.diagnostics().count(), 2);
    assert_eq!(check.compiler().verification_attempts, 0);
}
