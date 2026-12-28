//! Structured compiler diagnostic tests across all 8 language/safety families
//! plus multi-error recovery and cascade suppression.

use std::collections::BTreeMap;
use std::path::PathBuf;

use zil_base::{DiagnosticRole, FileId, ModuleId, ResultCategory, SourceUnit};
use zil_driver::{
    CompilationSession, CompileOptions, DiagnosticOutcome, OverlayEntry, OverlayInputView,
    compile_source,
};
#[cfg(feature = "ide")]
use zil_driver::{SemanticQueryOptions, SemanticQueryOutcome};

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

    #[cfg(feature = "ide")]
    {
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
}

#[test]
fn domain_contract_points_to_real_with_clause_and_suspension_checks_cfg_reachability() {
    let opts = CompileOptions::default();

    // 1. Domain contract violation in a function declaring `with @D^`:
    //    Contract related span MUST point at the actual `with @D^` contract, NEVER at `let n: i32 = 9;`.
    let domain_src = concat!(
        "struct Cell { v: i32 }\n",
        "fn bad_write<@D>(c: Cell@D) -> i32 with @D^ {\n",
        "    let n: i32 = 9;\n",
        "    c.*.v = n;\n",
        "    return c.*.v;\n",
        "}\n",
        "pub fn main() -> i32 {\n",
        "    var out: i32 = 0;\n",
        "    d: {\n",
        "        let c = Cell { v: 1 }@d;\n",
        "        out = bad_write(c);\n",
        "    }\n",
        "    return out;\n",
        "}\n",
    );
    let unit_dom = SourceUnit::new(
        FileId(0),
        ModuleId(0),
        "domain_contract.zil",
        domain_src.to_owned(),
    );
    let rep_dom = compile_source(&unit_dom, &opts);
    assert_eq!(rep_dom.status, ResultCategory::SafeReject);
    let dom_diag = rep_dom
        .diagnostics
        .iter()
        .find(|d| d.notes.iter().any(|n| n == "rule: domain-contract"))
        .unwrap_or_else(|| {
            panic!(
                "expected domain-contract diagnostic: {:?}",
                rep_dom.diagnostics
            )
        });
    let contract_rel = dom_diag
        .related
        .iter()
        .find(|r| r.role == DiagnosticRole::Contract)
        .unwrap_or_else(|| panic!("expected Contract related location: {:?}", dom_diag.related));
    let contract_span = contract_rel
        .span
        .expect("Contract related location must carry AST span");
    let contract_slice = &domain_src[contract_span.start..contract_span.end];
    assert!(
        contract_slice.contains("@D^"),
        "Contract related span must point to `with @D^`, got `{contract_slice}`"
    );
    assert!(
        !contract_slice.contains("let n"),
        "Contract related span must NEVER point to first body statement `let n`: `{contract_slice}`"
    );

    let dom_primary = dom_diag
        .span
        .expect("expected primary span on domain-contract");
    let dom_primary_slice = &domain_src[dom_primary.start..dom_primary.end];
    assert!(
        dom_primary_slice.contains("c.*.v = n") && !dom_primary_slice.contains("return"),
        "domain-contract primary span must point to offending write `c.*.v = n`, got `{dom_primary_slice}`"
    );

    // 1b. Boss exact snippet `c.*.v = 9; return 0;` — primary span MUST mark `c.*.v = 9`, NEVER `return 0`.
    let boss_domain_src = concat!(
        "struct Cell { v: i32 }\n",
        "fn bad_write<@D>(c: Cell@D) -> i32 with @D^ {\n",
        "    c.*.v = 9;\n",
        "    return 0;\n",
        "}\n",
        "pub fn main() -> i32 {\n",
        "    var out: i32 = 0;\n",
        "    d: {\n",
        "        let c = Cell { v: 1 }@d;\n",
        "        out = bad_write(c);\n",
        "    }\n",
        "    return out;\n",
        "}\n",
    );
    let rep_boss = compile_source(
        &SourceUnit::new(
            FileId(0),
            ModuleId(0),
            "boss_domain_write.zil",
            boss_domain_src.to_owned(),
        ),
        &opts,
    );
    assert_eq!(rep_boss.status, ResultCategory::SafeReject);
    let boss_diag = rep_boss
        .diagnostics
        .iter()
        .find(|d| d.notes.iter().any(|n| n == "rule: domain-contract"))
        .unwrap_or_else(|| {
            panic!(
                "expected domain-contract diagnostic: {:?}",
                rep_boss.diagnostics
            )
        });
    let boss_primary = boss_diag.span.expect("expected primary span");
    let boss_primary_slice = &boss_domain_src[boss_primary.start..boss_primary.end];
    assert!(
        boss_primary_slice.contains("c.*.v = 9") && !boss_primary_slice.contains("return 0"),
        "primary span for `c.*.v = 9; return 0;` must point to `c.*.v = 9`, got `{boss_primary_slice}`"
    );
    let boss_contract_span = boss_diag
        .related
        .iter()
        .find(|r| r.role == DiagnosticRole::Contract)
        .and_then(|r| r.span)
        .expect("expected Contract related span");
    let boss_contract_slice = &boss_domain_src[boss_contract_span.start..boss_contract_span.end];
    assert!(
        boss_contract_slice.contains("@D^"),
        "Contract related span must point to `with @D^`, got `{boss_contract_slice}`"
    );

    // 1c. Indirect unauthorized write via helper call `mutate_cell(c); return 0;`:
    //     primary span MUST point to the offending call `mutate_cell(c)`, NEVER `return 0`.
    let indirect_domain_src = concat!(
        "struct Cell { v: i32 }\n",
        "fn mutate_cell<@D>(c: Cell@D) with @D~ { c.*.v = 9; }\n",
        "fn bad_caller<@D>(c: Cell@D) -> i32 with @D^ {\n",
        "    mutate_cell(c);\n",
        "    return 0;\n",
        "}\n",
        "pub fn main() -> i32 {\n",
        "    var out: i32 = 0;\n",
        "    d: {\n",
        "        let c = Cell { v: 1 }@d;\n",
        "        out = bad_caller(c);\n",
        "    }\n",
        "    return out;\n",
        "}\n",
    );
    let rep_ind = compile_source(
        &SourceUnit::new(
            FileId(0),
            ModuleId(0),
            "indirect_domain_write.zil",
            indirect_domain_src.to_owned(),
        ),
        &opts,
    );
    assert_eq!(rep_ind.status, ResultCategory::SafeReject);
    let ind_diag = rep_ind
        .diagnostics
        .iter()
        .find(|d| d.notes.iter().any(|n| n == "rule: domain-contract"))
        .unwrap_or_else(|| {
            panic!(
                "expected domain-contract diagnostic: {:?}",
                rep_ind.diagnostics
            )
        });
    let ind_primary = ind_diag
        .span
        .expect("expected primary span on indirect call");
    let ind_primary_slice = &indirect_domain_src[ind_primary.start..ind_primary.end];
    assert!(
        ind_primary_slice.contains("mutate_cell") && !ind_primary_slice.contains("return 0"),
        "indirect domain-contract primary span must point to `mutate_cell(c)`, got `{ind_primary_slice}`"
    );

    // 2. Domain contract violation on an `impl` method declaring `with @D^`:
    //    Contract related span MUST point to the method's `with @D^`, not the method body!
    let method_contract_src = concat!(
        "struct Cell { v: i32 }\n",
        "impl Cell {\n",
        "    fn bad_method<@D>(c: Cell@D) -> i32 with @D^ {\n",
        "        let n: i32 = 1;\n",
        "        c.*.v = n;\n",
        "        return c.*.v;\n",
        "    }\n",
        "}\n",
        "pub fn main() -> i32 {\n",
        "    var out: i32 = 0;\n",
        "    d: {\n",
        "        let c = Cell { v: 1 }@d;\n",
        "        out = Cell.bad_method(c);\n",
        "    }\n",
        "    return out;\n",
        "}\n",
    );
    let unit_mc = SourceUnit::new(
        FileId(0),
        ModuleId(0),
        "method_contract.zil",
        method_contract_src.to_owned(),
    );
    let rep_mc = compile_source(&unit_mc, &opts);
    assert_eq!(rep_mc.status, ResultCategory::SafeReject);
    let mc_diag = rep_mc
        .diagnostics
        .iter()
        .find(|d| d.notes.iter().any(|n| n == "rule: domain-contract"))
        .unwrap_or_else(|| {
            panic!(
                "expected domain-contract diagnostic on method: {:?}",
                rep_mc.diagnostics
            )
        });
    let mc_primary = mc_diag.span.expect("expected method primary span");
    let mc_primary_slice = &method_contract_src[mc_primary.start..mc_primary.end];
    assert!(
        mc_primary_slice.contains("c.*.v = n") && !mc_primary_slice.contains("return"),
        "method domain-contract primary span must point to `c.*.v = n`, got `{mc_primary_slice}`"
    );
    let mc_rel = mc_diag
        .related
        .iter()
        .find(|r| r.role == DiagnosticRole::Contract)
        .unwrap_or_else(|| panic!("expected Contract related location: {:?}", mc_diag.related));
    let mc_span = mc_rel.span.expect("expected method Contract span");
    let mc_slice = &method_contract_src[mc_span.start..mc_span.end];
    assert!(
        mc_slice.contains("@D^") && !mc_slice.contains("let n"),
        "method Contract related span must point to `with @D^`, got `{mc_slice}`"
    );

    // 3. Borrow conflict with `yield_now()` ONLY inside an early-return branch:
    //    `yield_now()` CANNOT reach `x = 2;` -> MUST emit ZERO `SuspensionPoint`!
    let early_yield_src = concat!(
        "pub fn check_early(flag: bool) -> i32 {\n",
        "    var x: i32 = 1;\n",
        "    let r = x^;\n",
        "    if flag {\n",
        "        yield_now();\n",
        "        return 0;\n",
        "    }\n",
        "    x = 2;\n",
        "    return r.*;\n",
        "}\n",
        "pub fn main() -> i32 { return check_early(false); }\n",
    );
    let unit_ey = SourceUnit::new(
        FileId(0),
        ModuleId(0),
        "early_yield.zil",
        early_yield_src.to_owned(),
    );
    let rep_ey = compile_source(&unit_ey, &opts);
    assert_eq!(rep_ey.status, ResultCategory::SafeReject);
    let ey_diag = rep_ey
        .diagnostics
        .iter()
        .find(|d| d.notes.iter().any(|n| n == "rule: borrow-conflict"))
        .unwrap_or_else(|| {
            panic!(
                "expected borrow-conflict diagnostic: {:?}",
                rep_ey.diagnostics
            )
        });
    assert!(
        ey_diag
            .related
            .iter()
            .all(|r| r.role != DiagnosticRole::SuspensionPoint),
        "early-return branch yield_now() cannot reach conflict and must NOT emit SuspensionPoint: {:?}",
        ey_diag.related
    );

    // 4. Positive control: borrow conflict with `yield_now()` ACTUALLY on the path from borrow -> conflict:
    //    MUST emit `SuspensionPoint` pointing at `yield_now()`!
    let real_yield_src = concat!(
        "pub fn check_real() -> i32 {\n",
        "    var x: i32 = 1;\n",
        "    let r = x^;\n",
        "    yield_now();\n",
        "    x = 2;\n",
        "    return r.*;\n",
        "}\n",
        "pub fn main() -> i32 { return check_real(); }\n",
    );
    let unit_ry = SourceUnit::new(
        FileId(0),
        ModuleId(0),
        "real_yield.zil",
        real_yield_src.to_owned(),
    );
    let rep_ry = compile_source(&unit_ry, &opts);
    assert_eq!(rep_ry.status, ResultCategory::SafeReject);
    let ry_diag = rep_ry
        .diagnostics
        .iter()
        .find(|d| d.notes.iter().any(|n| n == "rule: borrow-conflict"))
        .unwrap_or_else(|| {
            panic!(
                "expected borrow-conflict diagnostic: {:?}",
                rep_ry.diagnostics
            )
        });
    let susp = ry_diag
        .related
        .iter()
        .find(|r| r.role == DiagnosticRole::SuspensionPoint)
        .unwrap_or_else(|| {
            panic!(
                "expected SuspensionPoint on real borrow->yield->conflict path: {:?}",
                ry_diag.related
            )
        });
    let susp_sp = susp.span.expect("expected span on real SuspensionPoint");
    let susp_slice = &real_yield_src[susp_sp.start..susp_sp.end];
    assert!(
        susp_slice.contains("yield_now"),
        "SuspensionPoint span must point at yield_now, got `{susp_slice}`"
    );
}
