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
