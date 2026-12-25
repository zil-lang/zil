use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use zil_base::{FileId, Limits, ModuleId, SourceUnit};
use zil_syntax::ast::*;
use zil_syntax::fix::migrate_15_to_20;
use zil_syntax::lexer::lex;
use zil_syntax::print::{print_module, strip_spans};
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
fn legacy_15_spellings_are_rejected_with_migration_diagnostics() {
    let cases = [
        (
            "fn f() { with x = 1 { let y = x; } }",
            "E-PARSE-WITH-REMOVED",
        ),
        ("fn f(x: &i32) {}", "E-PARSE-LEGACY-REF-TYPE"),
        ("fn f(x: &mut i32) {}", "E-PARSE-LEGACY-REF-TYPE"),
        ("fn f<life a>(x: i32^a) {}", "E-PARSE-LEGACY-LIFE"),
        (
            "type F = for<life a> fn(i32^a) -> i32^a",
            "E-PARSE-LEGACY-LIFE",
        ),
        (
            "fn f<@a>(x: i32^a) where 'a: 'b {}",
            "E-LEX-LIFETIME-REMOVED",
        ),
        ("fn f(x: i32) { let p = &x; }", "E-PARSE-LEGACY-BORROW"),
        ("fn f(x: i32) { let p = &mut x; }", "E-PARSE-LEGACY-BORROW"),
        ("fn f(p: i32^) { let v = *p; }", "E-PARSE-LEGACY-DEREF"),
        ("fn f(x: i32) { let y = ~x; }", "E-PARSE-LEGACY-BITNOT"),
        (
            "fn f(a: i32, b: i32) { let c = a ^ b; }",
            "E-PARSE-LEGACY-XOR",
        ),
        ("fn f(a: i32) { a ^= 1; }", "E-PARSE-LEGACY-XOR-ASSIGN"),
        ("fn f(x: i32?) -> i32? { return x?; }", "E-PARSE-LEGACY-TRY"),
        (
            "fn f(x: i32) { x match { ref a => {} } }",
            "E-PARSE-LEGACY-REF-PAT",
        ),
        (
            "fn f(x: i32) { x match { &a => {} } }",
            "E-PARSE-LEGACY-DEREF-PAT",
        ),
        ("fn f() { my_ext! { a + b } }", "E-PARSE-LEGACY-SYNTAX-EXT"),
        (
            "fn f(x: i32) { match x { _ => {} } }",
            "E-PARSE-LEGACY-MATCH",
        ),
        (
            "fn f<F: FnMut(i32) -> i32>(f: F) {}",
            "E-PARSE-LEGACY-CALLABLE",
        ),
        (
            "fn f() -> impl Display { return 1 }",
            "E-PARSE-LEGACY-IMPL-TYPE",
        ),
    ];
    for (src_text, expected_code) in cases {
        let parsed = parse(&source_unit(src_text));
        assert!(
            !parsed.is_ok(),
            "expected legacy syntax to be rejected: {src_text}"
        );
        assert!(
            parsed.diagnostics.iter().any(|d| d.code == expected_code),
            "source: {src_text}\nexpected {expected_code}, got: {:?}",
            parsed.diagnostics
        );
    }
}

#[test]
fn zil2_full_surface_parses_and_round_trips_identically() {
    let input = r#"struct @Graph<T>: u32 {
    nodes: [T],
}

struct @Arena {
    data: i32,
}

fn demo<@a, @b, T: Send + Share>(
    x: i32~a,
    y: [u8]^(a, b),
    p: T@a,
    raw_r: T^&,
    raw_w: T~&,
    opt_raw: T^&?,
    res: T?!E,
    ok_err: i32!E1 | E2,
    cb: for<@c> fn(i32^c) -> i32^c with sync,
) -> i32!E where @a: @b with @a{data~, _^}, self{x^}, sync {
    var v = 10;
    let r = v^;
    let w = v~;
    let d = r.*;
    let addr_r = v.^&;
    let addr_w = v.~&;
    let placed = v@a;
    let inv = !d;
    let neg_prop = !res!;
    let xored = d |^ 3;
    v |^= 1;
    let chained = opt?.field?.method(1)![0].*;
    let idx = opt?[0]?.x;
    let fb = opt ?? other ?? 0;
    let cmp_fb = opt ?? 0 == 1;
    let div_fb = opt ?? return .err(E {});
    opt ??= 42;
    let merged = grp: @a {
        let inner = 1@;
        return inner;
    };
    let synced = sync {
        let k = 1;
    };
    let handle = go@a {
        let j = 2;
    };
    let ext = #my_ext { a + b };
    opt match {
        t^? => {},
        u~ => {},
        .ok(val) => {},
        .err(e) => {},
        _ => {},
    };
    return .ok(v);
}
"#;
    let parsed1 = parse(&source_unit(input));
    assert!(
        parsed1.is_ok(),
        "ZIL 2.0 parse failed: {:?}",
        parsed1.diagnostics
    );
    let printed = print_module(&parsed1.module);
    let parsed2 = parse(&source_unit(&printed));
    assert!(
        parsed2.is_ok(),
        "re-parse failed:\ndiags={:?}\nprinted:\n{printed}",
        parsed2.diagnostics
    );
    let mut ast1 = parsed1.module;
    let mut ast2 = parsed2.module;
    strip_spans(&mut ast1);
    strip_spans(&mut ast2);
    assert_eq!(ast1, ast2, "AST mismatch after round-trip:\n{printed}");
}

#[test]
fn zil2_operator_precedence_matches_spec() {
    // 1. `??` is right-associative: `a ?? b ?? c` == `a ?? (b ?? c)`
    let parsed = parse(&source_unit(
        "fn f() { let x = a ?? b ?? c; let y = a ?? 0 == 1; let z = !ok()!; let w = a?.b()!.c; }",
    ));
    assert!(parsed.is_ok(), "{:?}", parsed.diagnostics);
    let ItemKind::Function(f) = &parsed.module.items[0].kind else {
        panic!()
    };
    let FunctionBody::Block(b) = &f.body else {
        panic!()
    };
    // x = a ?? (b ?? c)
    let StmtKind::Binding { value: vx, .. } = &b.statements[0].kind else {
        panic!()
    };
    let ExprKind::Coalesce { else_expr, .. } = &vx.kind else {
        panic!("expected Coalesce, got {:?}", vx.kind)
    };
    assert!(matches!(else_expr.kind, ExprKind::Coalesce { .. }));
    // y = (a ?? 0) == 1  (cmp < ?? < range)
    let StmtKind::Binding { value: vy, .. } = &b.statements[1].kind else {
        panic!()
    };
    let ExprKind::Binary {
        op: BinaryOp::Equal,
        left,
        ..
    } = &vy.kind
    else {
        panic!("expected Equal at root, got {:?}", vy.kind)
    };
    assert!(matches!(left.kind, ExprKind::Coalesce { .. }));
    // z = !(ok()!)
    let StmtKind::Binding { value: vz, .. } = &b.statements[2].kind else {
        panic!()
    };
    let ExprKind::Not { expr: inner } = &vz.kind else {
        panic!("expected Not at root, got {:?}", vz.kind)
    };
    assert!(matches!(inner.kind, ExprKind::Propagate { .. }));
    // w = OptionalChain { expr: a, postfix: [?.b, (), !, .c] }
    let StmtKind::Binding { value: vw, .. } = &b.statements[3].kind else {
        panic!()
    };
    let ExprKind::OptionalChain { postfix, .. } = &vw.kind else {
        panic!("expected OptionalChain, got {:?}", vw.kind)
    };
    assert_eq!(postfix.len(), 4);
    assert!(matches!(
        postfix[0],
        ChainStep::Member { optional: true, .. }
    ));
    assert!(matches!(postfix[1], ChainStep::Call { .. }));
    assert!(matches!(postfix[2], ChainStep::Propagate { .. }));
    assert!(matches!(
        postfix[3],
        ChainStep::Member {
            optional: false,
            ..
        }
    ));
}

#[test]
fn fix_rewrites_legacy_error_constructors_and_reserved_traits() {
    let input = r#"fn f<T: Transfer + Sync>(x: i32) -> i32!E {
    if x > 0 {
        return error_ok(x);
    }
    return error_err(E {});
}
"#;
    let migrated = migrate_15_to_20(&source_unit(input)).expect("migration succeeds");
    assert!(
        migrated.contains("fn f<T: Send + Share>"),
        "traits:\n{migrated}"
    );
    assert!(migrated.contains("return .ok(x);"), "error_ok:\n{migrated}");
    assert!(
        migrated.contains("return .err(E {});"),
        "error_err:\n{migrated}"
    );
}

#[test]
fn fix_preserves_user_declared_and_shadowed_legacy_names() {
    // 1. User-defined `fn error_ok` returning Result (must NOT change behavior from 42 to 41).
    let user_fn_res = "fn error_ok(x: i32) -> i32!i32 { .ok(x + 1) }\nfn main() -> i32 { let r: i32!i32 = error_ok(41); r ?? 0 }\n";
    assert_eq!(
        migrate_15_to_20(&source_unit(user_fn_res)).expect("default fix"),
        user_fn_res
    );
    assert_eq!(
        zil_syntax::fix::migrate_from_zero_nine(&source_unit(user_fn_res)).expect("from-09"),
        user_fn_res
    );

    // 2. User-defined `fn error_ok` returning plain i32 (must NOT turn into invalid `.ok(41)`).
    let user_fn_int = "fn error_ok(x: i32) -> i32 { x + 1 }\nfn main() -> i32 { error_ok(41) }\n";
    assert_eq!(
        migrate_15_to_20(&source_unit(user_fn_int)).expect("default fix"),
        user_fn_int
    );
    assert_eq!(
        zil_syntax::fix::migrate_from_zero_nine(&source_unit(user_fn_int)).expect("from-09"),
        user_fn_int
    );

    // 3. Generic user-defined `error_ok` / `error_err`, local shadowing, parameter, and import alias.
    let shadowed = r#"import helper as error_err;
trait Transfer {}
fn error_ok<T>(x: T) -> T { x }
fn call_local(f: fn(i32) -> i32) -> i32 {
    let error_ok = f;
    error_ok(41)
}
fn call_param(error_ok: fn(i32) -> i32) -> i32 {
    error_ok(41)
}
fn use_trait<T: Transfer>(x: T) -> T {
    let _ = error_err(x);
    error_ok::<T>(x)
}
"#;
    let fixed_default = migrate_15_to_20(&source_unit(shadowed)).expect("default fix");
    assert_eq!(fixed_default, shadowed, "shadowed names were altered");
    let fixed_twice = migrate_15_to_20(&source_unit(&fixed_default)).expect("idempotent");
    assert_eq!(fixed_twice, shadowed);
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
    for rel in [
        "lib/std",
        "examples",
        "conformance",
        "tests",
        "validation",
        "benches",
        "crates",
    ] {
        collect_zil_files(&repo_root.join(rel), &mut files);
    }
    assert!(
        files.len() >= 1800,
        "expected >= 1800 corpus files, found {}",
        files.len()
    );
    let limits = Limits::default();
    let mut checked = 0usize;
    for file in files {
        let text = fs::read_to_string(&file).expect("read zil file");
        let src = SourceUnit::new(FileId(0), ModuleId(0), file.to_string_lossy(), text);
        let parsed1 = parse_with_limits(&src, &limits);
        if !parsed1.is_ok() {
            // Skip intentional parse-negative fixtures.
            continue;
        }
        let printed = print_module(&parsed1.module);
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
    assert!(checked >= 1800, "only round-tripped {checked} files");
}
