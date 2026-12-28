//! Structured compiler diagnostic tests across all 8 language/safety families
//! plus multi-error recovery and cascade suppression.

use std::collections::BTreeMap;
use std::path::PathBuf;

use zil_base::{DiagnosticRole, FileId, ModuleId, ResultCategory, SourceUnit};
use zil_driver::{
    CompilationSession, CompileOptions, DiagnosticOutcome, OverlayEntry, OverlayInputView,
    SemanticQueryOptions, SemanticQueryOutcome, compile_source,
};

fn compile_str(src: &str) -> zil_driver::CompileReport {
    let unit = SourceUnit::new(FileId(0), ModuleId(0), "diag_family.zil", src);
    compile_source(&unit, &CompileOptions::default())
}

#[test]
fn type_mismatch_and_generic_trait_bound_carry_concrete_types_and_related_spans() {
    // 1. Concrete type mismatch
    let r1 = compile_str("pub fn main() -> i32 { return true; }\n");
    assert_eq!(r1.status, ResultCategory::SafeReject);
    let d1 = r1
        .diagnostics
        .iter()
        .find(|d| d.code == "E-TYPE-MISMATCH")
        .unwrap_or_else(|| panic!("expected E-TYPE-MISMATCH, got {:?}", r1.diagnostics));
    assert!(
        d1.message.contains("bool") && d1.message.contains("i32"),
        "expected concrete types in message, got: {}",
        d1.message
    );

    // 2. Generic trait bound violation includes concrete type + trait DefinedHere related span
    let r2 = compile_str(
        r#"
pub trait Printable {
    fn tag(self^) -> i32;
}
pub struct Plain { pub v: i32, }
fn use_it<T: Printable>(x: T^) -> i32 { return x.tag(); }
pub fn main() -> i32 {
    let p = Plain { v: 1 };
    return use_it(p^);
}
"#,
    );
    assert_eq!(r2.status, ResultCategory::SafeReject);
    let d2 = r2
        .diagnostics
        .iter()
        .find(|d| d.code == "E-GENERIC-ARGUMENT")
        .unwrap_or_else(|| panic!("expected E-GENERIC-ARGUMENT, got {:?}", r2.diagnostics));
    assert!(
        d2.message.contains("Plain") && d2.message.contains("Printable"),
        "got: {}",
        d2.message
    );
    assert!(
        d2.related
            .iter()
            .any(|r| r.role == DiagnosticRole::DefinedHere && r.span.is_some()),
        "expected DefinedHere span for trait decl: {:?}",
        d2.related
    );
}

#[test]
fn closure_domain_async_trust_and_borrow_diagnostics_carry_structured_evidence() {
    // 3. Borrow conflict: BorrowCreated + LaterUse
    let r_borrow = compile_str(
        r#"
pub fn main() -> i32 {
    var x: i32 = 1;
    let r = x^;
    x = 2;
    return r.*;
}
"#,
    );
    assert_eq!(r_borrow.status, ResultCategory::SafeReject);
    let d_borrow = r_borrow
        .diagnostics
        .iter()
        .find(|d| d.code == "E-SAFETY-SOLVE")
        .expect("expected borrow conflict");
    assert!(
        d_borrow
            .related
            .iter()
            .any(|r| r.role == DiagnosticRole::BorrowCreated && r.span.is_some()),
        "{:?}",
        d_borrow.related
    );
    assert!(
        d_borrow
            .related
            .iter()
            .any(|r| r.role == DiagnosticRole::LaterUse && r.span.is_some()),
        "{:?}",
        d_borrow.related
    );

    // 4. Closure callable kind mismatch carries Expected span + callable hierarchy note
    let r_closure = compile_str(
        r#"
fn bad_closure() -> #Fn^(i32) -> i32 {
    var count: i32 = 0;
    return (x: i32) => {
        count = count + x;
        return count;
    };
}
pub fn main() -> i32 { return 0; }
"#,
    );
    assert_eq!(r_closure.status, ResultCategory::SafeReject);
    let d_cl = r_closure
        .diagnostics
        .iter()
        .find(|d| d.code == "E-TYPE-MISMATCH")
        .unwrap_or_else(|| panic!("expected closure mismatch, got {:?}", r_closure.diagnostics));
    assert!(
        d_cl.notes.iter().any(|n| n.contains("Fn^")),
        "expected callable hierarchy note: {:?}",
        d_cl.notes
    );
    assert!(
        d_cl.related
            .iter()
            .any(|r| r.role == DiagnosticRole::Expected && r.span.is_some()),
        "expected Expected return span: {:?}",
        d_cl.related
    );

    // 5. First-class domain `with @D^` write violation carries domain-contract rule + Contract span
    let r_domain = compile_str(
        r#"
struct Cell { pub v: i32, }
fn bad_write<@D>(c: Cell@D) -> i32 with @D^ {
    c.*.v = 9;
    return c.*.v;
}
pub fn main() -> i32 {
    var out: i32 = 0;
    d: {
        let c = Cell { v: 1 }@d;
        out = bad_write(c);
    }
    return out;
}
"#,
    );
    assert_eq!(r_domain.status, ResultCategory::SafeReject);
    let d_dom = r_domain
        .diagnostics
        .iter()
        .find(|d| d.code == "E-SAFETY-SOLVE")
        .unwrap_or_else(|| {
            panic!(
                "expected domain contract violation, got {:?}",
                r_domain.diagnostics
            )
        });
    assert!(
        d_dom.notes.iter().any(|n| n.contains("domain-contract")),
        "expected domain-contract rule note: {:?}",
        d_dom.notes
    );
    assert!(
        d_dom
            .related
            .iter()
            .any(|r| r.role == DiagnosticRole::Contract && r.span.is_some()),
        "expected Contract related span: {:?}",
        d_dom.related
    );

    // 6. Async suspending call inside `defer` carries SuspensionPoint + DefinedHere callee span
    let r_async = compile_str(
        r#"
fn sleeper() -> i32 {
    yield_now();
    return 1;
}
pub fn main() -> i32 {
    defer {
        let _ = sleeper();
    }
    return 0;
}
"#,
    );
    assert_eq!(r_async.status, ResultCategory::SafeReject);
    let d_async = r_async
        .diagnostics
        .iter()
        .find(|d| d.code == "E-LOOP-CONTROL")
        .unwrap_or_else(|| {
            panic!(
                "expected defer-suspend error, got {:?}",
                r_async.diagnostics
            )
        });
    assert!(
        d_async
            .related
            .iter()
            .any(|r| r.role == DiagnosticRole::SuspensionPoint && r.span.is_some()),
        "expected SuspensionPoint span: {:?}",
        d_async.related
    );
    assert!(
        d_async
            .related
            .iter()
            .any(|r| r.role == DiagnosticRole::DefinedHere && r.span.is_some()),
        "expected callee DefinedHere span: {:?}",
        d_async.related
    );

    // 7. `with trust` call outside `trust { ... }` carries Contract span + manual review note
    let r_trust = compile_str(
        r#"
fn danger() -> i32 with trust { return 7; }
pub fn main() -> i32 { return danger(); }
"#,
    );
    assert_eq!(r_trust.status, ResultCategory::SafeReject);
    let d_trust = r_trust
        .diagnostics
        .iter()
        .find(|d| d.code == "E-UNSAFE-REQUIRED")
        .unwrap_or_else(|| panic!("expected E-UNSAFE-REQUIRED, got {:?}", r_trust.diagnostics));
    assert!(
        d_trust
            .related
            .iter()
            .any(|r| r.role == DiagnosticRole::Contract && r.span.is_some()),
        "expected Contract span: {:?}",
        d_trust.related
    );
    assert!(
        d_trust.notes.iter().any(|n| n.contains("manual review")),
        "expected manual review note: {:?}",
        d_trust.notes
    );
}

#[test]
fn resource_limit_and_multi_error_recovery_preserve_semantic_queries() {
    // 8. ResourceLimit carries human function name + real span + --work-profile note
    let mut opts = CompileOptions::default();
    opts.limits.max_analysis_steps = 80;
    let body = format!(
        "pub fn deep_work() -> i32 {{ var x: i32 = 1; {} return x; }}\npub fn main() -> i32 {{ return deep_work(); }}\n",
        "x += 1; ".repeat(128)
    );
    let unit = SourceUnit::new(FileId(0), ModuleId(0), "limit.zil", body);
    let r_lim = compile_source(&unit, &opts);
    assert_eq!(r_lim.status, ResultCategory::ResourceLimit);
    let d_lim = r_lim
        .diagnostics
        .iter()
        .find(|d| d.category == ResultCategory::ResourceLimit)
        .expect("expected ResourceLimit diagnostic");
    assert!(
        d_lim.message.contains("deep_work")
            || d_lim.message.contains("main")
            || d_lim.message.contains("max_analysis_steps=80"),
        "expected function name or limit cap in ResourceLimit message: {}",
        d_lim.message
    );
    assert!(d_lim.span.is_some(), "expected real span on ResourceLimit");
    assert!(
        d_lim.notes.iter().any(|n| n.contains("--work-profile")),
        "expected --work-profile note: {:?}",
        d_lim.notes
    );

    // 9. Multi-error recovery: two independent errors in separate functions both report
    //    while semantic queries STILL resolve cleanly in the healthy function.
    let multi = r#"
pub fn healthy(n: i32) -> i32 {
    let doubled: i32 = n + n;
    return doubled;
}
pub fn broken_one() -> i32 {
    return true;
}
pub fn broken_two() -> i32 {
    return unknown_sym;
}
pub fn main() -> i32 {
    return healthy(3);
}
"#;
    let root = PathBuf::from("/virtual/diag_recovery");
    let entry = root.join("main.zil");
    let mut entries = BTreeMap::new();
    entries.insert(
        entry.clone(),
        OverlayEntry::Text {
            text: multi.into(),
            version: Some(1),
        },
    );
    let view = OverlayInputView::memory_only(1, entries);
    let mut session = CompilationSession::new();
    let diag_report = session.diagnose(&entry, &view, &CompileOptions::default());
    assert_eq!(diag_report.outcome, DiagnosticOutcome::SemanticReject);
    assert!(
        diag_report
            .diagnostics()
            .iter()
            .any(|d| d.code == "E-TYPE-MISMATCH"),
        "{:?}",
        diag_report.diagnostics()
    );
    assert!(
        diag_report
            .diagnostics()
            .iter()
            .any(|d| d.code == "E-NAME-UNRESOLVED"),
        "{:?}",
        diag_report.diagnostics()
    );

    let q_opts = SemanticQueryOptions::fast(CompileOptions::default());
    let SemanticQueryOutcome::Ready { snapshot, .. } =
        session.semantic_query_snapshot(&entry, &view, &q_opts)
    else {
        panic!("expected partial semantic snapshot on multi-error file");
    };
    let fid = snapshot.file_id_for_path(&entry).unwrap();
    let off = multi.find("doubled;").unwrap();
    let hover = snapshot.hover_at(fid, off).expect("hover in healthy fn");
    assert!(hover.ty.contains("i32"), "got {}", hover.ty);
    let refs = snapshot
        .references_at(fid, off, true)
        .expect("refs in healthy fn");
    assert_eq!(refs.references.len(), 2);
}
