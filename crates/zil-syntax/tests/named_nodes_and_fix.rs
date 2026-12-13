use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use zil_base::{FileId, Limits, ModuleId, SourceUnit};
use zil_syntax::fix::migrate_15_to_20;
use zil_syntax::lexer::lex;
use zil_syntax::print::{PrintStyle, print_module_with_style, strip_spans};
use zil_syntax::syntax_table::{NodeForm, SYNTAX_TABLE, entry, surface};
use zil_syntax::token::{Symbol, TokenKind};
use zil_syntax::{parse, parse_with_limits};

fn source_unit(text: &str) -> SourceUnit {
    SourceUnit::new(FileId(0), ModuleId(0), "test.zil", text)
}

#[test]
fn syntax_table_entries_are_complete_and_precedence_matches_spec() {
    let mut forms = HashSet::new();
    for row in SYNTAX_TABLE {
        assert!(
            forms.insert(row.form),
            "duplicate NodeForm in SYNTAX_TABLE: {:?}",
            row.form
        );
        assert!(!row.surface.is_empty(), "empty surface for {:?}", row.form);
        assert!(
            !row.node_name.is_empty(),
            "empty node_name for {:?}",
            row.form
        );
        assert!(
            !row.description.is_empty(),
            "empty description for {:?}",
            row.form
        );
    }
    // §2.6: `??` binds looser than `..`/`..=` and tighter than comparisons.
    let cmp_prec = entry(NodeForm::Equal).precedence;
    let coalesce_prec = entry(NodeForm::Coalesce).precedence;
    let range_prec = entry(NodeForm::Range).precedence;
    assert!(
        cmp_prec < coalesce_prec && coalesce_prec < range_prec,
        "expected cmp ({cmp_prec}) < coalesce ({coalesce_prec}) < range ({range_prec})"
    );
    assert_eq!(surface(NodeForm::RefShared), "^");
    assert_eq!(surface(NodeForm::RefUnique), "~");
    assert_eq!(surface(NodeForm::ScopePtr), "@");
    assert_eq!(surface(NodeForm::RawPtrRead), "^&");
    assert_eq!(surface(NodeForm::RawPtrWrite), "~&");
    assert_eq!(surface(NodeForm::Deref), ".*");
    assert_eq!(surface(NodeForm::AddrOfRead), ".^&");
    assert_eq!(surface(NodeForm::AddrOfWrite), ".~&");
    assert_eq!(surface(NodeForm::Propagate), "!");
    assert_eq!(surface(NodeForm::OptionalChainDot), "?.");
    assert_eq!(surface(NodeForm::OptionalChainIndex), "?[");
    assert_eq!(surface(NodeForm::Coalesce), "??");
    assert_eq!(surface(NodeForm::CoalesceAssign), "??=");
    assert_eq!(surface(NodeForm::Xor), "|^");
    assert_eq!(surface(NodeForm::XorAssign), "|^=");
}

#[test]
fn lexer_longest_match_handles_all_zil2_tokens() {
    let input = "!= ?? ??= ?. ?[ .* .^& .~& |^ |^= @ .. ..= ... ^ ~ ! ? & *";
    let src = source_unit(input);
    let lexed = lex(&src);
    assert!(lexed.diagnostics.is_empty(), "{:?}", lexed.diagnostics);
    let symbols: Vec<Symbol> = lexed
        .tokens
        .iter()
        .filter_map(|tok| match tok.kind {
            TokenKind::Symbol(sym) => Some(sym),
            TokenKind::Whitespace | TokenKind::Eof => None,
            other => panic!("unexpected non-symbol token: {other:?}"),
        })
        .collect();
    assert_eq!(
        symbols,
        vec![
            Symbol::BangEq,
            Symbol::QuestionQuestion,
            Symbol::QuestionQuestionEq,
            Symbol::QuestionDot,
            Symbol::QuestionLBracket,
            Symbol::DotStar,
            Symbol::DotCaretAmp,
            Symbol::DotTildeAmp,
            Symbol::BarCaret,
            Symbol::BarCaretEq,
            Symbol::At,
            Symbol::DotDot,
            Symbol::DotDotEq,
            Symbol::Ellipsis,
            Symbol::Caret,
            Symbol::Tilde,
            Symbol::Bang,
            Symbol::Question,
            Symbol::Amp,
            Symbol::Star,
        ]
    );
}

#[test]
fn with_statement_is_rejected_with_migration_diagnostic() {
    let src = source_unit("fn main() { with x = 1 { let y = x; } }");
    let parsed = parse(&src);
    assert!(!parsed.is_ok(), "legacy `with x = expr` must be rejected");
    assert!(
        parsed
            .diagnostics
            .iter()
            .any(|d| d.code == "E-PARSE-WITH-REMOVED"),
        "expected E-PARSE-WITH-REMOVED, got: {:?}",
        parsed.diagnostics
    );
}

#[test]
fn fix_migrates_15_types_expressions_patterns_and_preserves_comments() {
    let input = r#"// keep leading comment
fn demo<life a, T: Transfer + Sync>(
    x: &'a mut i32,
    y: &'a [u8],
    res: E!T?,
    opt_ref: &'a mut (E!i32)?,
    ref_to_opt: &'a mut ((E!i32)?),
    cb: for<life b> fn(&'b i32) -> &'b i32,
) -> E!i32 {
    var v = 10;
    let p = &v;
    let q = &mut v;
    let d = *p;
    let inv = ~d;
    let xored = d ^ 3;
    v ^= 1;
    let ok_val = res?;
    match p {
        ref a => {}
        ref mut b => {}
    }
    return ok_val;
}
"#;
    let migrated = migrate_15_to_20(&source_unit(input)).expect("migration succeeds");
    assert!(
        migrated.contains("// keep leading comment"),
        "comment was lost:\n{migrated}"
    );
    assert!(
        migrated.contains("fn demo<@a, T: Send + Share>("),
        "generics/bounds not migrated:\n{migrated}"
    );
    assert!(migrated.contains("x: i32~a,"), "ref mut:\n{migrated}");
    assert!(migrated.contains("y: [u8]^a,"), "ref slice:\n{migrated}");
    assert!(migrated.contains("res: T?!E,"), "error union:\n{migrated}");
    assert!(
        migrated.contains("opt_ref: (i32!E)~a?,"),
        "optional ref mut error:\n{migrated}"
    );
    assert!(
        migrated.contains("ref_to_opt: ((i32!E)?)~a,"),
        "ref mut to optional error:\n{migrated}"
    );
    assert!(
        migrated.contains("cb: for<@b> fn(i32^b) -> i32^b,"),
        "for<@b>:\n{migrated}"
    );
    assert!(migrated.contains(") -> i32!E {"), "ret error:\n{migrated}");
    assert!(migrated.contains("let p = v^;"), "borrow:\n{migrated}");
    assert!(migrated.contains("let q = v~;"), "borrow mut:\n{migrated}");
    assert!(migrated.contains("let d = p.*;"), "deref:\n{migrated}");
    assert!(migrated.contains("let inv = !d;"), "bitnot:\n{migrated}");
    assert!(
        migrated.contains("let xored = d |^ 3;"),
        "bitxor:\n{migrated}"
    );
    assert!(migrated.contains("v |^= 1;"), "bitxor assign:\n{migrated}");
    assert!(
        migrated.contains("let ok_val = res!;"),
        "propagate:\n{migrated}"
    );
    assert!(migrated.contains("a^ =>"), "ref pattern:\n{migrated}");
    assert!(migrated.contains("b~ =>"), "ref mut pattern:\n{migrated}");
}

#[test]
fn fix_migrates_syntax_extension_and_error_constructors() {
    let input = r#"syntax use ext.macros as my_ext;
fn f() -> E!i32 {
    let x = my_ext! { a + b };
    if x > 0 {
        return error_ok(x);
    }
    return error_err(E {});
}
"#;
    let migrated = migrate_15_to_20(&source_unit(input)).expect("migration succeeds");
    assert!(
        migrated.contains("#my_ext { a + b }"),
        "syntax ext:\n{migrated}"
    );
    assert!(migrated.contains("return .ok(x);"), "error_ok:\n{migrated}");
    assert!(
        migrated.contains("return .err(E {});"),
        "error_err:\n{migrated}"
    );
}

fn collect_zil_files(dir: &Path, out: &mut Vec<PathBuf>) {
    if !dir.is_dir() {
        return;
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .expect("read dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            collect_zil_files(&p, out);
        } else if p.extension().and_then(|s| s.to_str()) == Some("zil") {
            out.push(p);
        }
    }
}

#[test]
fn printer_round_trips_zil_corpus_modules() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");
    let mut files = Vec::new();
    for rel in ["lib/std", "examples", "conformance", "tests"] {
        collect_zil_files(&repo_root.join(rel), &mut files);
    }
    assert!(
        files.len() >= 100,
        "expected >= 100 corpus files, found {}",
        files.len()
    );
    let limits = Limits::default();
    let mut checked = 0usize;
    for file in files {
        let text = fs::read_to_string(&file).expect("read zil file");
        let src = SourceUnit::new(FileId(0), ModuleId(0), file.to_string_lossy(), text);
        let parsed1 = parse_with_limits(&src, &limits);
        if !parsed1.is_ok() {
            // Skip intentional parse-negative fixtures if any.
            continue;
        }
        let printed = print_module_with_style(&parsed1.module, PrintStyle::Zil15);
        let src2 = SourceUnit::new(FileId(0), ModuleId(0), "printed.zil", printed.clone());
        let parsed2 = parse_with_limits(&src2, &limits);
        assert!(
            parsed2.is_ok(),
            "re-parse failed for {}:\ndiags={:?}\nprinted:\n{}",
            file.display(),
            parsed2.diagnostics,
            printed
        );
        let mut ast1 = parsed1.module;
        let mut ast2 = parsed2.module;
        strip_spans(&mut ast1);
        strip_spans(&mut ast2);
        assert_eq!(
            ast1,
            ast2,
            "AST mismatch after parse->print->parse for {}\nprinted:\n{}",
            file.display(),
            printed
        );
        checked += 1;
    }
    assert!(checked >= 20, "only round-tripped {checked} files");
}
