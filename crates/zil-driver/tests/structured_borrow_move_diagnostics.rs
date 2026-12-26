use zil_base::{DiagnosticRole, FileId, ModuleId, Phase, ResultCategory, SourceUnit};
use zil_driver::{CompilationSession, CompileOptions, Stage};

fn compile(session: &mut CompilationSession, src: &str) -> zil_driver::CompileReport {
    let unit = SourceUnit::new(
        FileId(0),
        ModuleId(0),
        "main.zil".to_string(),
        src.to_string(),
    );
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    session.compile_source_with_observer(&unit, &opts, &mut |_| {})
}

fn slice_span(src: &str, sp: zil_base::Span) -> &str {
    &src[sp.start..sp.end]
}

#[test]
fn c4_borrow_conflict_has_primary_rule_origin_borrow_created_and_later_use() {
    let src = r#"pub fn main() -> i32 {
    var x: i32 = 1;
    let r: i32^ = x^;
    let m: i32~ = x~;
    m.* = 2;
    return r.*;
}
"#;
    let mut session = CompilationSession::new();
    let rep = compile(&mut session, src);
    assert_eq!(rep.status, ResultCategory::SafeReject);
    assert_eq!(rep.phase, Phase::Analyze);
    assert_eq!(rep.diagnostics.len(), 1, "{:?}", rep.diagnostics);

    let d = &rep.diagnostics[0];
    assert_eq!(d.code, "E-SAFETY-SOLVE");
    assert!(d.message.contains("LoanConflict"), "{}", d.message);
    assert!(
        d.notes.iter().any(|n| n == "rule: borrow-conflict"),
        "expected rule note, got {:?}",
        d.notes
    );
    assert!(
        d.notes.iter().any(|n| n.starts_with("origin:")),
        "expected origin note, got {:?}",
        d.notes
    );
    let primary = d.span.expect("borrow conflict must carry primary span");
    let primary_text = slice_span(src, primary);
    assert!(
        primary_text.contains("x~") || primary_text.contains("m"),
        "primary span should point to conflicting mutable borrow, got `{primary_text}`"
    );

    let created = d
        .related
        .iter()
        .find(|r| r.role == DiagnosticRole::BorrowCreated)
        .expect("must include BorrowCreated related location");
    let created_span = created.span.expect("BorrowCreated must carry source span");
    assert!(
        created_span.start < primary.start,
        "BorrowCreated ({created_span:?}) must precede conflict ({primary:?})"
    );
    assert!(
        created.ir.is_some(),
        "BorrowCreated must preserve IR evidence"
    );

    let later = d
        .related
        .iter()
        .find(|r| r.role == DiagnosticRole::LaterUse)
        .expect("must include LaterUse related location");
    let later_span = later.span.expect("LaterUse must carry source span");
    assert!(
        later_span.start > primary.start,
        "LaterUse ({later_span:?}) must follow conflict ({primary:?})"
    );
}

#[test]
fn c4_move_after_use_has_primary_rule_and_prior_move_related_location() {
    let src = r#"fn consume<T>(v: T) { _ = v; }
pub fn main() -> i32 {
    var val: i32 = 10;
    let p: i32~ = val~;
    consume(p);
    p.* = 20;
    return val;
}
"#;
    let mut session = CompilationSession::new();
    let rep = compile(&mut session, src);
    assert_eq!(rep.status, ResultCategory::SafeReject);
    assert_eq!(rep.phase, Phase::Analyze);
    assert_eq!(rep.diagnostics.len(), 1, "{:?}", rep.diagnostics);

    let d = &rep.diagnostics[0];
    assert_eq!(d.code, "E-SAFETY-SOLVE");
    assert!(
        d.notes.iter().any(|n| n == "rule: use-after-move"),
        "expected use-after-move rule note, got {:?}",
        d.notes
    );
    let primary = d.span.expect("use-after-move must carry primary span");
    let move_rel = d
        .related
        .iter()
        .find(|r| r.role == DiagnosticRole::ConflictingAccess)
        .expect("must include prior move related location");
    let move_span = move_rel.span.expect("prior move must carry source span");
    assert!(
        move_span.start < primary.start,
        "prior move ({move_span:?}) must precede second use ({primary:?})"
    );
    assert!(
        move_rel.message.contains("moved here"),
        "expected 'moved here' message, got {:?}",
        move_rel.message
    );
}

#[test]
fn c4_two_independent_errors_reported_separately_and_match_incremental_parity() {
    let valid_base = r#"fn consume<T>(v: T) { _ = v; }
fn bad_in_same_fn() -> i32 {
    var x: i32 = 1;
    let r: i32^ = x^;
    let a: i32 = r.*;
    var z: i32 = 10;
    let pz: i32~ = z~;
    consume(pz);
    return a + z;
}
fn other_fn() -> i32 {
    var y: i32 = 2;
    let ry: i32^ = y^;
    return ry.*;
}
pub fn main() -> i32 {
    return bad_in_same_fn() + other_fn();
}
"#;

    // Two independent errors in the SAME function (`x` borrow conflict + `pz` use-after-move)
    // PLUS a third independent error in `other_fn` (`y` borrow conflict).
    let multi_err = r#"fn consume<T>(v: T) { _ = v; }
fn bad_in_same_fn() -> i32 {
    var x: i32 = 1;
    let r: i32^ = x^;
    let m: i32~ = x~;
    m.* = 2;
    let a: i32 = r.*;
    var z: i32 = 10;
    let pz: i32~ = z~;
    consume(pz);
    pz.* = 20;
    return a + z;
}
fn other_fn() -> i32 {
    var y: i32 = 2;
    let ry: i32^ = y^;
    let my: i32~ = y~;
    my.* = 3;
    return ry.*;
}
pub fn main() -> i32 {
    return bad_in_same_fn() + other_fn();
}
"#;

    // 1. Cold ordinary compilation.
    let mut cold_session = CompilationSession::new();
    let r_cold = compile(&mut cold_session, multi_err);
    assert_eq!(r_cold.status, ResultCategory::SafeReject);
    assert_eq!(
        r_cold.diagnostics.len(),
        3,
        "expected exactly 3 independent structured diagnostics (2 in bad_in_same_fn + 1 in other_fn), got {}: {:#?}",
        r_cold.diagnostics.len(),
        r_cold.diagnostics
    );
    let borrow_count = r_cold
        .diagnostics
        .iter()
        .filter(|d| d.notes.iter().any(|n| n == "rule: borrow-conflict"))
        .count();
    let move_count = r_cold
        .diagnostics
        .iter()
        .filter(|d| d.notes.iter().any(|n| n == "rule: use-after-move"))
        .count();
    assert_eq!(
        borrow_count, 2,
        "expected 2 borrow conflicts: {:#?}",
        r_cold.diagnostics
    );
    assert_eq!(
        move_count, 1,
        "expected 1 use-after-move: {:#?}",
        r_cold.diagnostics
    );
    for d in &r_cold.diagnostics {
        assert_eq!(d.code, "E-SAFETY-SOLVE");
        assert!(
            d.span.is_some(),
            "every diagnostic must have primary span: {d:?}"
        );
        assert!(
            !d.related.is_empty(),
            "every diagnostic must have related location: {d:?}"
        );
    }

    // 2. Incremental compilation after warming session on valid_base -> EXACT parity with cold!
    let mut inc_session = CompilationSession::new();
    let r_warm = compile(&mut inc_session, valid_base);
    assert_eq!(r_warm.status, ResultCategory::Success);
    assert_eq!(r_warm.verification_runs, 1);

    let r_inc = compile(&mut inc_session, multi_err);
    assert_eq!(r_inc.status, r_cold.status);
    assert_eq!(r_inc.phase, r_cold.phase);
    assert_eq!(
        r_inc.diagnostics, r_cold.diagnostics,
        "incremental and ordinary paths must produce identical structured diagnostics"
    );

    // 3. Restoring valid code succeeds with full verification (acceptance set unchanged).
    let r_fixed = compile(&mut inc_session, valid_base);
    assert_eq!(r_fixed.status, ResultCategory::Success);
    assert_eq!(r_fixed.verification_runs, 1);
}

fn line_of(src: &str, offset: usize) -> usize {
    src.as_bytes()[..offset]
        .iter()
        .filter(|b| **b == b'\n')
        .count()
        + 1
}

#[test]
fn c4_1_reaching_move_killed_by_reinit_reports_only_surviving_branch() {
    let src = "fn consume<T>(v: T){ _ = v; }
pub fn check(flag: bool) -> i32 {
    var x = 1;
    var y = 2;
    var p = x~;
    if flag {
        consume(p);
        p = y~;
    } else {
        consume(p);
    }
    p.* = 20;
    return 7;
}
pub fn main() -> i32 { check(true) }";

    // Control: removing the else-branch move leaves `p` initialized on all paths.
    let no_bad = src.replace("} else {\n        consume(p);", "} else {");
    let mut ctrl_session = CompilationSession::new();
    let ctrl = compile(&mut ctrl_session, &no_bad);
    assert_eq!(ctrl.status, ResultCategory::Success);

    let mut session = CompilationSession::new();
    let rep = compile(&mut session, src);
    assert_eq!(rep.status, ResultCategory::SafeReject);
    assert_eq!(rep.diagnostics.len(), 1, "{:#?}", rep.diagnostics);
    let d = &rep.diagnostics[0];
    assert_eq!(d.code, "E-SAFETY-SOLVE");
    assert!(
        d.notes.iter().any(|n| n == "rule: use-after-move"),
        "expected use-after-move rule note, got {:?}",
        d.notes
    );
    assert_eq!(line_of(src, d.span.expect("primary span").start), 12);
    let move_lines: Vec<usize> = d
        .related
        .iter()
        .filter(|r| r.role == DiagnosticRole::ConflictingAccess)
        .filter_map(|r| r.span.map(|sp| line_of(src, sp.start)))
        .collect();
    assert_eq!(
        move_lines,
        vec![10],
        "line 7 move was killed by line 8 reinit; only line 10 must be reported: {d:#?}"
    );
}

#[test]
fn c4_1_dual_branch_moves_without_reinit_report_both_origins() {
    let src = "fn consume<T>(v: T){ _ = v; }
pub fn check(flag: bool) -> i32 {
    var x = 1;
    var p = x~;
    if flag {
        consume(p);
    } else {
        consume(p);
    }
    p.* = 20;
    return 7;
}
pub fn main() -> i32 { check(true) }";

    let mut session = CompilationSession::new();
    let rep = compile(&mut session, src);
    assert_eq!(rep.status, ResultCategory::SafeReject);
    assert_eq!(rep.diagnostics.len(), 1, "{:#?}", rep.diagnostics);
    let d = &rep.diagnostics[0];
    assert_eq!(d.code, "E-SAFETY-SOLVE");
    assert!(
        d.notes.iter().any(|n| n == "rule: use-after-move"),
        "expected use-after-move rule note, got {:?}",
        d.notes
    );
    assert_eq!(line_of(src, d.span.expect("primary span").start), 10);
    let move_lines: Vec<usize> = d
        .related
        .iter()
        .filter(|r| r.role == DiagnosticRole::ConflictingAccess)
        .filter_map(|r| r.span.map(|sp| line_of(src, sp.start)))
        .collect();
    assert_eq!(
        move_lines,
        vec![6, 8],
        "both branch moves reach line 10 and must be emitted: {d:#?}"
    );
}

#[test]
fn c4_1_call_return_and_field_reinit_kill_prior_move() {
    let src_call_reinit = "fn consume<T>(v: T){ _ = v; }
fn id_ref(r: i32~) -> i32~ { return r; }
pub fn check(flag: bool) -> i32 {
    var x = 1;
    var y = 2;
    var p = x~;
    if flag {
        consume(p);
        p = id_ref(y~);
    } else {
        consume(p);
    }
    p.* = 20;
    return 7;
}
pub fn main() -> i32 { check(true) }";

    let mut session = CompilationSession::new();
    let rep = compile(&mut session, src_call_reinit);
    assert_eq!(rep.status, ResultCategory::SafeReject);
    assert_eq!(rep.diagnostics.len(), 1, "{:#?}", rep.diagnostics);
    let d = &rep.diagnostics[0];
    let move_lines: Vec<usize> = d
        .related
        .iter()
        .filter(|r| r.role == DiagnosticRole::ConflictingAccess)
        .filter_map(|r| r.span.map(|sp| line_of(src_call_reinit, sp.start)))
        .collect();
    assert_eq!(
        move_lines,
        vec![11],
        "call-return reinit on line 9 must kill line 8 move, leaving only line 11: {d:#?}"
    );

    // Field-level re-initialization (`pair.a = z~`) must kill the prior field-level
    // move in the `then` branch while preserving the surviving `else` branch move.
    let src_field_reinit = "fn consume<T>(v: T){ _ = v; }
struct PairRef { a: i32~, b: i32~ }
pub fn check(flag: bool) -> i32 {
    var x = 1;
    var y = 2;
    var z = 3;
    var pair = PairRef { a: x~, b: y~ };
    if flag {
        consume(pair.a);
        pair.a = z~;
    } else {
        consume(pair.a);
    }
    pair.a.* = 20;
    return 7;
}
pub fn main() -> i32 { check(true) }";

    let mut field_session = CompilationSession::new();
    let rep_field = compile(&mut field_session, src_field_reinit);
    assert_eq!(rep_field.status, ResultCategory::SafeReject);
    assert_eq!(
        rep_field.diagnostics.len(),
        1,
        "{:#?}",
        rep_field.diagnostics
    );
    let df = &rep_field.diagnostics[0];
    assert!(
        df.notes.iter().any(|n| n == "rule: use-after-move"),
        "expected use-after-move rule note, got {:?}",
        df.notes
    );
    let field_move_lines: Vec<usize> = df
        .related
        .iter()
        .filter(|r| r.role == DiagnosticRole::ConflictingAccess)
        .filter_map(|r| r.span.map(|sp| line_of(src_field_reinit, sp.start)))
        .collect();
    assert_eq!(
        field_move_lines,
        vec![12],
        "line 9 move of pair.a was killed by line 10 reinit; only line 12 must be reported: {df:#?}"
    );
}

#[test]
fn c4_2_same_struct_disjoint_fields_reported_independently() {
    let tmpl = "pub struct Pair { pub x: i32, pub y: i32, }
pub fn main() -> i32 {
    var pair = Pair { x: 0, y: 0 };
    let r = pair.x^;
    pair.x = 1;
    let a = r.*;
    let t = pair.y^;
    pair.y = 2;
    return a + t.*;
}";

    for (x_bad, y_bad, expected_count) in [
        (false, false, 0usize),
        (true, false, 1usize),
        (false, true, 1usize),
        (true, true, 2usize),
    ] {
        let src = tmpl
            .replace("pair.x = 1;", if x_bad { "pair.x = 1;" } else { "" })
            .replace("pair.y = 2;", if y_bad { "pair.y = 2;" } else { "" });
        let mut session = CompilationSession::new();
        let rep = compile(&mut session, &src);
        assert_eq!(
            rep.status,
            if expected_count == 0 {
                ResultCategory::Success
            } else {
                ResultCategory::SafeReject
            },
            "x_bad={x_bad} y_bad={y_bad}: {rep:#?}"
        );
        assert_eq!(
            rep.diagnostics.len(),
            expected_count,
            "x_bad={x_bad} y_bad={y_bad}: {:#?}",
            rep.diagnostics
        );
        for d in &rep.diagnostics {
            assert_eq!(d.code, "E-SAFETY-SOLVE");
            assert!(d.notes.iter().any(|n| n == "rule: borrow-conflict"));
            assert!(d.span.is_some());
            assert!(
                d.related
                    .iter()
                    .any(|r| r.role == DiagnosticRole::BorrowCreated)
            );
            assert!(d.related.iter().any(|r| r.role == DiagnosticRole::LaterUse));
        }
        if x_bad {
            assert!(
                rep.diagnostics.iter().any(|d| d.message.contains("pair.x")),
                "expected pair.x borrow conflict: {:#?}",
                rep.diagnostics
            );
        }
        if y_bad {
            assert!(
                rep.diagnostics.iter().any(|d| d.message.contains("pair.y")),
                "expected pair.y borrow conflict: {:#?}",
                rep.diagnostics
            );
        }
    }
}
