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
    error_ok.<T>(x)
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

#[test]
fn explicit_dot_lt_type_apply_disambiguation_migration_and_roundtrip() {
    // 1. `g(f<a, b>(x))` remains TWO comparison arguments, whereas `g(f.<a, b>(x))` is ONE generic call arg.
    let cmp_parsed = parse(&source_unit("fn test() { g(f<a, b>(x)); }"));
    assert!(cmp_parsed.is_ok(), "{:?}", cmp_parsed.diagnostics);
    let ItemKind::Function(cmp_fn) = &cmp_parsed.module.items[0].kind else {
        panic!("expected fn");
    };
    let FunctionBody::Block(cmp_blk) = &cmp_fn.body else {
        panic!("expected block");
    };
    let StmtKind::Expression { expr: cmp_call, .. } = &cmp_blk.statements[0].kind else {
        panic!("expected expr stmt");
    };
    let ExprKind::Call {
        arguments: cmp_args,
        ..
    } = &cmp_call.kind
    else {
        panic!("expected call");
    };
    assert_eq!(
        cmp_args.len(),
        2,
        "g(f<a,b>(x)) must parse as two comparison args"
    );
    assert!(matches!(
        cmp_args[0].value.kind,
        ExprKind::Binary {
            op: BinaryOp::Less,
            ..
        }
    ));
    assert!(matches!(
        cmp_args[1].value.kind,
        ExprKind::Binary {
            op: BinaryOp::Greater,
            ..
        }
    ));

    let gen_parsed = parse(&source_unit("fn test() { g(f.<A, B>(x)); }"));
    assert!(gen_parsed.is_ok(), "{:?}", gen_parsed.diagnostics);
    let ItemKind::Function(gen_fn) = &gen_parsed.module.items[0].kind else {
        panic!("expected fn");
    };
    let FunctionBody::Block(gen_blk) = &gen_fn.body else {
        panic!("expected block");
    };
    let StmtKind::Expression { expr: gen_call, .. } = &gen_blk.statements[0].kind else {
        panic!("expected expr stmt");
    };
    let ExprKind::Call {
        arguments: gen_args,
        ..
    } = &gen_call.kind
    else {
        panic!("expected call");
    };
    assert_eq!(
        gen_args.len(),
        1,
        "g(f.<A,B>(x)) must parse as one generic call arg"
    );
    assert!(matches!(
        gen_args[0].value.kind,
        ExprKind::Call { ref callee, .. } if matches!(callee.kind, ExprKind::TypeApply { .. })
    ));

    // 2. Full `.<T>` matrix: calls, methods, optional chains, static constructors,
    //    records, generic fn values, dyn specialized slots, nested `>>`, block/match continuations.
    let legacy_src = r#"// Keep comment ::<i32> untouched!
type R = dyn Read { fn pick::<i32>; fn pick::<Vec<Vec<u8>>>; };
fn demo(obj: Box?, flag: bool) {
    let note = "keep string ::<u8> untouched";
    let a = f::<A, B>(x);
    let b = obj.m::<T>();
    let c = obj?.m::<Vec<i32>>();
    let d = Vec::<u8>.new();
    let e = S::<T> { x: 1 };
    let fv = f::<i32>;
    let blk = { f }::<i32>(1);
    let mt = (flag match { true => f, false => f, })::<i32>(1);
}
"#;
    // Strict parser must reject legacy `::<T>` with `E-PARSE-LEGACY-TURBOFISH`.
    let strict_err = parse(&source_unit(legacy_src));
    assert!(!strict_err.is_ok());
    assert!(
        strict_err
            .diagnostics
            .iter()
            .any(|d| d.code == "E-PARSE-LEGACY-TURBOFISH"),
        "expected E-PARSE-LEGACY-TURBOFISH, got {:?}",
        strict_err.diagnostics
    );

    // Parse legacy AST, migrate with `migrate_15_to_20`, verify span-stripped AST equivalence
    // AND comment/string preservation AND canonical print roundtrip!
    let legacy_parsed =
        zil_syntax::parse_for_09_migrate(&source_unit(legacy_src), &zil_base::Limits::default());
    assert!(legacy_parsed.is_ok(), "{:?}", legacy_parsed.diagnostics);
    let migrated = migrate_15_to_20(&source_unit(legacy_src)).expect("migration succeeds");
    assert!(migrated.contains("// Keep comment ::<i32> untouched!"));
    assert!(migrated.contains("\"keep string ::<u8> untouched\""));
    assert!(migrated.contains("fn pick.<i32>;"));
    assert!(migrated.contains("f.<A, B>(x)"));
    assert!(migrated.contains("obj?.m.<Vec<i32>>()"));
    assert!(migrated.contains("Vec.<u8>.new()"));
    assert!(migrated.contains("S.<T> { x: 1 }"));

    // Idempotent second run!
    let migrated2 = migrate_15_to_20(&source_unit(&migrated)).expect("second migration");
    assert_eq!(migrated, migrated2);

    // Span-stripped AST equivalence between legacy AST and migrated AST!
    let migrated_parsed = parse(&source_unit(&migrated));
    assert!(
        migrated_parsed.is_ok(),
        "{:?}\n{migrated}",
        migrated_parsed.diagnostics
    );
    let mut ast_old = legacy_parsed.module;
    let mut ast_new = migrated_parsed.module.clone();
    strip_spans(&mut ast_old);
    strip_spans(&mut ast_new);
    assert_eq!(
        ast_old, ast_new,
        "span-stripped AST mismatch after ::<T> -> .<T> migration"
    );

    // Canonical print roundtrip!
    let printed = print_module(&migrated_parsed.module);
    let reparsed = parse(&source_unit(&printed));
    assert!(reparsed.is_ok(), "{:?}\n{printed}", reparsed.diagnostics);
    let mut ast_printed = reparsed.module;
    strip_spans(&mut ast_printed);
    assert_eq!(
        ast_new, ast_printed,
        "canonical print roundtrip mismatch:\n{printed}"
    );
}

#[test]
fn final_syntax_fix_preserves_optional_call_and_roundtrips_all_forms() {
    let valid_010 = r#"trust extern "C" fn safe_c(x: i32) -> i32;

pub #spec assume c_contract { safe_c }
#proof local_proof { safe_c }

fn factory() -> (fn() -> i32 with trust) {
    return raw_reader;
}

fn raw_reader() -> i32 with sync, trust {
    var arr = [b'A'; 4];
    let slice = arr[0..=2]^;
    let first = slice[0] :> i64;
    trust { first:>i32 }
}

fn opt_call_and_chain(cb: (fn(i32) -> i32)?, pair: (i32, i32)?) -> i32 {
    let a = cb?(41) ?? 0;
    let b = pair?.0 ?? 0;
    let c = Some(b'\x01') match {
        Some(v) => v:>i32,
        None => 0,
    };
    a + b + c
}
"#;
    // 1. Default `zil fix` must NOT alter valid 0.10 source (including `cb?(41)` and tail expressions).
    let fixed_default = migrate_15_to_20(&source_unit(valid_010)).expect("default fix");
    assert_eq!(
        fixed_default, valid_010,
        "default fix altered valid 0.10 source"
    );
    assert!(fixed_default.contains("cb?(41)"));

    // 2. Canonical print roundtrip preserves span-stripped AST across all finalized 0.10 forms.
    let parsed1 = parse(&source_unit(valid_010));
    assert!(parsed1.is_ok(), "{:?}", parsed1.diagnostics);
    let printed = print_module(&parsed1.module);
    let parsed2 = parse(&source_unit(&printed));
    assert!(parsed2.is_ok(), "{:?}\n{printed}", parsed2.diagnostics);
    let mut a1 = parsed1.module;
    let mut a2 = parsed2.module;
    strip_spans(&mut a1);
    strip_spans(&mut a2);
    assert_eq!(a1, a2, "roundtrip mismatch:\n{printed}");

    // 3. Legacy `unsafe` + `::<T>` + old `?` propagation + `cb?(x)` migrates cleanly and is idempotent.
    let legacy = r#"fn f<T>(x: i32?, cb: (fn(i32) -> i32)?) -> i32? {
    // keep unsafe { } and ::<T> in comment
    let s = "keep unsafe { } and ::<T> in string"
    let v = x?
    let w = id::<i32>(v)
    let u = cb?(w) ?? 0
    return unsafe { Some(u) }
}
"#;
    let m1 = zil_syntax::fix::migrate_from_zero_nine(&source_unit(legacy))
        .expect("--from-09 legacy migrate");
    assert!(m1.contains("let v = x!;"), "{m1}");
    assert!(m1.contains("id.<i32>(v);"), "{m1}");
    assert!(m1.contains("cb?(w) ?? 0;"), "{m1}");
    assert!(m1.contains("return trust { Some(u) };"), "{m1}");
    assert!(m1.contains("// keep unsafe { } and ::<T> in comment"));
    assert!(m1.contains("\"keep unsafe { } and ::<T> in string\""));
    let m2 = migrate_15_to_20(&source_unit(&m1)).expect("idempotent default pass");
    assert_eq!(m1, m2, "default fix after migration not idempotent");
    let m3 = zil_syntax::fix::migrate_from_zero_nine(&source_unit(&m1))
        .expect("idempotent --from-09 pass");
    assert_eq!(m1, m3, "--from-09 migration not idempotent");

    // 4. Default `zil fix` upgrading `unsafe` / `::<T>` on a 0.10 file must NEVER turn
    // consuming `Fn()` into `Fn^()` or append `;` to a closure block tail expression.
    let v010_with_unsafe_and_turbo = r#"fn make<F: Fn() -> i32>(f: F) -> #Fn() -> i32 {
    let g = move () => {
        let v = id::<i32>(f());
        unsafe { v }
    };
    return move () => {
        let out = g();
        out
    };
}
"#;
    let upgraded = migrate_15_to_20(&source_unit(v010_with_unsafe_and_turbo))
        .expect("default fix safe 0.10 upgrade");
    assert!(upgraded.contains("F: Fn() -> i32"), "{upgraded}");
    assert!(upgraded.contains("-> #Fn() -> i32"), "{upgraded}");
    assert!(!upgraded.contains("Fn^"), "{upgraded}");
    assert!(upgraded.contains("id.<i32>(f());"), "{upgraded}");
    assert!(upgraded.contains("trust { v }"), "{upgraded}");
    assert!(upgraded.contains("\n        out\n    };"), "{upgraded}");
}

#[test]
fn fix_preserves_user_names_and_diagnoses_ambiguous_from_09_none() {
    let user_error_ok = r#"fn error_ok(x: i32) -> i32!i32 { .ok(x + 1) }
fn main() -> i32 {
    let r: i32!i32 = error_ok(41);
    r ?? 0
}
"#;
    assert_eq!(
        migrate_15_to_20(&source_unit(user_error_ok)).expect("default fix"),
        user_error_ok
    );
    let user_error_ok_inline = "fn error_ok(x:i32)->i32!i32 { .ok(x+1) }\nfn main()->i32 { let r:i32!i32 = error_ok(41); r ?? 0 }\n";
    assert_eq!(
        zil_syntax::fix::migrate_from_zero_nine(&source_unit(user_error_ok_inline))
            .expect("--from-09 fix"),
        user_error_ok_inline
    );

    let user_error_ok_plain = r#"fn error_ok(x: i32) -> i32 { x + 1 }
fn main() -> i32 { error_ok(41) }
"#;
    assert_eq!(
        migrate_15_to_20(&source_unit(user_error_ok_plain)).expect("default fix"),
        user_error_ok_plain
    );

    let user_trait_transfer = r#"trait Transfer { fn id(self^) -> i32; }
fn run<T: Transfer>(v: T^) -> i32 { v.id() }
"#;
    assert_eq!(
        migrate_15_to_20(&source_unit(user_trait_transfer)).expect("default fix"),
        user_trait_transfer
    );

    // Valid 0.10 code with `if let None = x` is preserved by default `zil fix`,
    // while explicit `zil fix --from-09` diagnoses the silent 0.9 catch-all binding shift.
    let old_none = r#"fn main() -> i32 {
    let x: i32? = Option.Some(1);
    if let None = x { 7 } else { 9 }
}
"#;
    assert_eq!(
        migrate_15_to_20(&source_unit(old_none)).expect("default fix keeps valid 0.10"),
        old_none
    );
    let err = zil_syntax::fix::migrate_from_zero_nine(&source_unit(old_none))
        .expect_err("--from-09 must diagnose bare None pattern");
    assert!(
        err.iter().any(|d| d.code == "E-FIX-AMBIGUOUS-NONE"),
        "expected E-FIX-AMBIGUOUS-NONE, got {err:?}"
    );

    let decl_none = "fn None() -> i32 { 1 }\n";
    let decl_err = zil_syntax::fix::migrate_from_zero_nine(&source_unit(decl_none))
        .expect_err("--from-09 must diagnose declaration named None");
    assert!(
        decl_err.iter().any(|d| d.code == "E-FIX-AMBIGUOUS-NONE"),
        "expected E-FIX-AMBIGUOUS-NONE, got {decl_err:?}"
    );
}

#[test]
fn fix_mixed_legacy_none_ambiguity_method_none_and_comment_preservation() {
    // 1. Mixed legacy (`unsafe` or `::<T>`) + bare `None` pattern MUST fail closed with
    //    `E-FIX-AMBIGUOUS-NONE` in BOTH default `zil fix` and `--from-09`.
    let mixed_unsafe = "fn main() -> i32 { let x: i32? = Option.Some(1); unsafe { if let None = x { 7 } else { 9 } } }\n";
    let err_default_u = migrate_15_to_20(&source_unit(mixed_unsafe))
        .expect_err("default fix must reject mixed unsafe + bare None");
    assert!(
        err_default_u
            .iter()
            .any(|d| d.code == "E-FIX-AMBIGUOUS-NONE"),
        "{err_default_u:?}"
    );
    let err_09_u = zil_syntax::fix::migrate_from_zero_nine(&source_unit(mixed_unsafe))
        .expect_err("--from-09 must reject mixed unsafe + bare None");
    assert!(
        err_09_u.iter().any(|d| d.code == "E-FIX-AMBIGUOUS-NONE"),
        "{err_09_u:?}"
    );

    let mixed_turbo = "fn id<T>(x: T) -> T { x }\nfn main() -> i32 { let x: i32? = Option.Some(1); if let None = id::<i32?>(x) { 7 } else { 9 } }\n";
    let err_default_t = migrate_15_to_20(&source_unit(mixed_turbo))
        .expect_err("default fix must reject mixed ::<T> + bare None");
    assert!(
        err_default_t
            .iter()
            .any(|d| d.code == "E-FIX-AMBIGUOUS-NONE"),
        "{err_default_t:?}"
    );

    // 2. Qualified inherent/trait method named `None` MUST NOT trigger E-FIX-AMBIGUOUS-NONE.
    let method_none = "struct S {}\nimpl S { fn None(self^) -> i32 { 42 } }\nfn main() -> i32 { let s = S {}; s.None() }\n";
    assert_eq!(
        migrate_15_to_20(&source_unit(method_none)).expect("default fix keeps method None"),
        method_none
    );
    assert_eq!(
        zil_syntax::fix::migrate_from_zero_nine(&source_unit(method_none))
            .expect("--from-09 keeps method None"),
        method_none
    );

    // 3. Comments inside `|^=` / `|^` and generic scope arguments MUST stay verbatim and idempotent.
    let comment_xor =
        "fn main() -> i32 { var x = 1i32; x /* ^= */ |^= 3i32; (x /* ^ */ |^ 0i32) }\n";
    for out in [
        migrate_15_to_20(&source_unit(comment_xor)).expect("default comment_xor"),
        zil_syntax::fix::migrate_from_zero_nine(&source_unit(comment_xor))
            .expect("--from-09 comment_xor"),
    ] {
        assert_eq!(out, comment_xor);
        assert_eq!(
            migrate_15_to_20(&source_unit(&out)).expect("idempotent comment_xor"),
            comment_xor
        );
    }

    let scope_comment = "struct Holder<@a> { pointer: i32^a, }\nfn peek<@a>(h: Holder</*keep*/ @a>^) -> i32 { h.pointer.* }\nfn main() -> i32 { 42 }\n";
    for out in [
        migrate_15_to_20(&source_unit(scope_comment)).expect("default scope_comment"),
        zil_syntax::fix::migrate_from_zero_nine(&source_unit(scope_comment))
            .expect("--from-09 scope_comment"),
    ] {
        assert_eq!(out, scope_comment);
        assert_eq!(
            migrate_15_to_20(&source_unit(&out)).expect("idempotent scope_comment"),
            scope_comment
        );
    }
}
