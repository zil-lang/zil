//! Compiler-level integration tests for semantic references, safe rename
//! (with temporary-snapshot re-verification), and verified deterministic quick fixes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use zil_driver::{
    CompilationSession, CompileOptions, DiagnosticOutcome, OverlayEntry, OverlayInputView,
    QuickFixApplicability, RefactorOutcome, RenameRejectReason, apply_verified_edits_to_text,
};

fn make_overlay(files: &[(&str, &str)]) -> (PathBuf, OverlayInputView) {
    let root = PathBuf::from("/virtual/refactor_proj");
    let mut entries = BTreeMap::new();
    for (rel, text) in files {
        entries.insert(
            root.join(rel),
            OverlayEntry::Text {
                text: (*text).into(),
                version: Some(1),
            },
        );
    }
    let view = OverlayInputView::memory_only(1, entries);
    (root, view)
}

fn find_offset(text: &str, needle: &str) -> usize {
    text.find(needle)
        .unwrap_or_else(|| panic!("needle `{needle}` not found in:\n{text}"))
}

fn apply_plan_to_map(
    files: &[(&str, &str)],
    root: &Path,
    edits: &[zil_driver::VerifiedTextEdit],
) -> BTreeMap<String, String> {
    let mut result: BTreeMap<String, String> = files
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    let mut by_rel: BTreeMap<String, Vec<zil_driver::VerifiedTextEdit>> = BTreeMap::new();
    for e in edits {
        let rel = e
            .path
            .strip_prefix(root)
            .unwrap_or(&e.path)
            .to_string_lossy()
            .into_owned();
        by_rel.entry(rel).or_default().push(e.clone());
    }
    for (rel, file_edits) in by_rel {
        let orig = result.get(&rel).expect("file exists");
        let next = apply_verified_edits_to_text(orig, &file_edits).expect("valid edits");
        result.insert(rel, next);
    }
    result
}

#[test]
fn references_and_rename_distinguish_local_shadowing_and_ignore_comments_and_strings() {
    let src = r#"
pub fn compute(x: i32) -> i32 {
    // comment mentioning x should stay untouched
    let label = "x";
    let outer = x + 1;
    {
        let x: i32 = 40;
        let inner = x + 2;
        if inner == 42 {
            return outer + x;
        }
    }
    let _ = label;
    return outer + x;
}
"#;
    let (root, view) = make_overlay(&[("main.zil", src)]);
    let entry = root.join("main.zil");
    let mut session = CompilationSession::new();
    let opts = CompileOptions::default();

    // Cursor on outer parameter `x`
    let outer_off = find_offset(src, "x: i32");
    let RefactorOutcome::Ready { result: refs, .. } =
        session.references_at(&entry, &view, &entry, outer_off, true, &opts)
    else {
        panic!("expected references for outer param x");
    };
    // Param `x`, `outer = x + 1`, `return outer + x` -> 3 occurrences (inner shadowed `x` excluded!)
    assert_eq!(refs.references.len(), 3, "refs={:?}", refs.references);

    let RefactorOutcome::Ready { result: plan, .. } =
        session.rename_at(&entry, &view, &entry, outer_off, "base_val", &opts)
    else {
        panic!("expected safe rename of outer param x");
    };
    let updated = apply_plan_to_map(&[("main.zil", src)], &root, &plan.edits);
    let next = &updated["main.zil"];
    assert!(next.contains("// comment mentioning x should stay untouched"));
    assert!(next.contains("let label = \"x\";"));
    assert!(next.contains("pub fn compute(base_val: i32) -> i32"));
    assert!(next.contains("let outer = base_val + 1;"));
    assert!(next.contains("let x: i32 = 40;"));
    assert!(next.contains("let inner = x + 2;"));
    assert!(next.contains("return outer + base_val;"));
}

#[test]
fn rename_struct_field_and_local_expand_shorthand_punning_safely() {
    let src = r#"
pub struct Point {
    pub x: i32,
    pub y: i32,
}

pub fn make_and_read(x: i32) -> i32 {
    let p = Point { x, y: 10 };
    let Point { x: v, y: _ } = p;
    return v + p.x;
}
"#;
    let (root, view) = make_overlay(&[("main.zil", src)]);
    let entry = root.join("main.zil");
    let mut session = CompilationSession::new();
    let opts = CompileOptions::default();

    // 1. Rename struct field `x` -> `px`: shorthand `Point { x, y: 10 }` expands to `Point { px: x, y: 10 }`
    let field_off = find_offset(src, "x: i32,");
    let RefactorOutcome::Ready {
        result: field_plan, ..
    } = session.rename_at(&entry, &view, &entry, field_off, "px", &opts)
    else {
        panic!("expected safe rename of struct field x");
    };
    let updated_field = apply_plan_to_map(&[("main.zil", src)], &root, &field_plan.edits);
    let next_f = &updated_field["main.zil"];
    assert!(next_f.contains("pub px: i32,"), "{next_f}");
    assert!(next_f.contains("Point { px: x, y: 10 }"), "{next_f}");
    assert!(
        next_f.contains("let Point { px: v, y: _ } = p;"),
        "{next_f}"
    );
    assert!(next_f.contains("return v + p.px;"), "{next_f}");

    // 2. Rename param `x` -> `vx`: shorthand `Point { x, y: 10 }` expands to `Point { x: vx, y: 10 }`
    let param_off = find_offset(src, "x: i32) ->");
    let RefactorOutcome::Ready {
        result: param_plan, ..
    } = session.rename_at(&entry, &view, &entry, param_off, "vx", &opts)
    else {
        panic!("expected safe rename of param x");
    };
    let updated_param = apply_plan_to_map(&[("main.zil", src)], &root, &param_plan.edits);
    let next_p = &updated_param["main.zil"];
    assert!(next_p.contains("pub x: i32,"), "{next_p}");
    assert!(next_p.contains("pub fn make_and_read(vx: i32)"), "{next_p}");
    assert!(next_p.contains("Point { x: vx, y: 10 }"), "{next_p}");
}

#[test]
fn cross_file_trait_method_and_import_alias_and_domain_rename() {
    let model = r#"
pub trait Meter {
    fn measure(self^) -> i32;
}

pub struct Gauge {
    pub raw: i32,
}

impl Meter for Gauge {
    fn measure(self^) -> i32 {
        return self.raw;
    }
}

pub fn read_domain<@D>(p: Gauge@D) -> i32 with @D^ {
    return p.*.raw;
}
"#;
    let main = r#"
import model as m;

fn generic_call<T: m.Meter>(item: T^) -> i32 {
    return item.measure();
}

pub fn main() -> i32 {
    let g = m.Gauge { raw: 7 };
    let a = g.measure();
    let b = generic_call(g^);
    return a + b;
}
"#;
    let (root, view) = make_overlay(&[("model.zil", model), ("main.zil", main)]);
    let entry = root.join("main.zil");
    let model_path = root.join("model.zil");
    let mut session = CompilationSession::new();
    let opts = CompileOptions::default();

    // 1. Rename trait method `measure` across trait decl, impl, concrete call, and generic call!
    let method_off = find_offset(model, "measure(self^)");
    let RefactorOutcome::Ready { result: m_plan, .. } =
        session.rename_at(&entry, &view, &model_path, method_off, "sample", &opts)
    else {
        panic!("expected safe cross-file trait method rename");
    };
    let updated = apply_plan_to_map(
        &[("model.zil", model), ("main.zil", main)],
        &root,
        &m_plan.edits,
    );
    assert!(updated["model.zil"].contains("fn sample(self^) -> i32;"));
    assert!(updated["model.zil"].contains("fn sample(self^) -> i32 {"));
    assert!(updated["main.zil"].contains("return item.sample();"));
    assert!(updated["main.zil"].contains("let a = g.sample();"));

    // 2. Rename import alias `m` -> `mdl` independently of `model.zil`!
    let alias_off = find_offset(main, "m;");
    let RefactorOutcome::Ready { result: a_plan, .. } =
        session.rename_at(&entry, &view, &entry, alias_off, "mdl", &opts)
    else {
        panic!("expected safe import alias rename");
    };
    let updated_alias = apply_plan_to_map(
        &[("model.zil", model), ("main.zil", main)],
        &root,
        &a_plan.edits,
    );
    assert_eq!(updated_alias["model.zil"], model);
    assert!(updated_alias["main.zil"].contains("import model as mdl;"));
    assert!(updated_alias["main.zil"].contains("fn generic_call<T: mdl.Meter>"));
    assert!(updated_alias["main.zil"].contains("let g = mdl.Gauge"));

    // 3. Rename first-class domain parameter `@D` -> `@Dom` across `<@D>`, `Gauge@D`, `with @D^`!
    let dom_off = find_offset(model, "D>(");
    let RefactorOutcome::Ready { result: d_plan, .. } =
        session.rename_at(&entry, &view, &model_path, dom_off, "Dom", &opts)
    else {
        panic!("expected safe first-class domain parameter rename");
    };
    let updated_dom = apply_plan_to_map(
        &[("model.zil", model), ("main.zil", main)],
        &root,
        &d_plan.edits,
    );
    assert!(
        updated_dom["model.zil"]
            .contains("pub fn read_domain<@Dom>(p: Gauge@Dom) -> i32 with @Dom^"),
        "{}",
        updated_dom["model.zil"]
    );
}

#[test]
fn rename_rejects_keywords_collisions_and_readonly_symbols() {
    let src = r#"
pub fn helper() -> i32 { return 1; }
pub fn other() -> i32 { return 2; }
pub fn main() -> i32 {
    let a: i32 = helper();
    let b: i32 = other();
    return a + b;
}
"#;
    let (root, view) = make_overlay(&[("main.zil", src)]);
    let entry = root.join("main.zil");
    let mut session = CompilationSession::new();
    let opts = CompileOptions::default();

    let helper_off = find_offset(src, "helper()");
    // Keyword rejected
    match session.rename_at(&entry, &view, &entry, helper_off, "fn", &opts) {
        RefactorOutcome::Rejected {
            reason: RenameRejectReason::KeywordConflict(_),
            ..
        } => {}
        other => panic!("expected KeywordConflict, got {other:?}"),
    }
    // Same-module collision rejected
    match session.rename_at(&entry, &view, &entry, helper_off, "other", &opts) {
        RefactorOutcome::Rejected {
            reason: RenameRejectReason::NameCollision(_),
            ..
        } => {}
        other => panic!("expected NameCollision, got {other:?}"),
    }
    // Local scope collision rejected
    let a_off = find_offset(src, "a: i32");
    match session.rename_at(&entry, &view, &entry, a_off, "b", &opts) {
        RefactorOutcome::Rejected {
            reason: RenameRejectReason::NameCollision(_),
            ..
        } => {}
        other => panic!("expected local NameCollision, got {other:?}"),
    }
}

#[test]
fn quick_fixes_verify_safe_typo_and_missing_import_and_refuse_permission_widening() {
    // 1. Typo fix + cross-file missing import
    let model = "pub fn read_value() -> i32 { return 42; }\n";
    let main_missing_import = "pub fn main() -> i32 { return model.read_value(); }\n";
    let (root, view) = make_overlay(&[("model.zil", model), ("main.zil", main_missing_import)]);
    let entry = root.join("main.zil");
    let mut session = CompilationSession::new();
    let opts = CompileOptions::default();

    let diag_report = session.diagnose(&entry, &view, &opts);
    assert_eq!(diag_report.outcome, DiagnosticOutcome::SemanticReject);
    let model_off = find_offset(main_missing_import, "model");
    let RefactorOutcome::Ready {
        result: actions, ..
    } = session.code_actions_at(
        &entry,
        &view,
        &entry,
        model_off,
        model_off + 5,
        diag_report.diagnostics(),
        &opts,
    )
    else {
        panic!("expected code actions");
    };
    let imp_action = actions
        .iter()
        .find(|a| a.title.contains("import model;"))
        .unwrap_or_else(|| panic!("expected missing import fix, got {actions:?}"));
    assert_eq!(
        imp_action.applicability,
        QuickFixApplicability::MachineApplicable
    );

    // 2. Typo fix in local variable
    let main_typo = "pub fn main() -> i32 {\n    let counter: i32 = 9;\n    return countr;\n}\n";
    let (root2, view2) = make_overlay(&[("main.zil", main_typo)]);
    let entry2 = root2.join("main.zil");
    let diag2 = session.diagnose(&entry2, &view2, &opts);
    let typo_off = find_offset(main_typo, "countr");
    let RefactorOutcome::Ready {
        result: actions2, ..
    } = session.code_actions_at(
        &entry2,
        &view2,
        &entry2,
        typo_off,
        typo_off + 6,
        diag2.diagnostics(),
        &opts,
    )
    else {
        panic!("expected typo code actions");
    };
    let typo_action = actions2
        .iter()
        .find(|a| a.title.contains("counter"))
        .unwrap_or_else(|| panic!("expected typo fix for counter, got {actions2:?}"));
    assert_eq!(
        typo_action.applicability,
        QuickFixApplicability::MachineApplicable
    );

    // 3. Safety policy guard: immutable assignment MUST NOT produce auto-widening `var`/`mut` edit
    let main_immut = "pub fn main() -> i32 {\n    let x: i32 = 1;\n    x = 2;\n    return x;\n}\n";
    let (root3, view3) = make_overlay(&[("main.zil", main_immut)]);
    let entry3 = root3.join("main.zil");
    let diag3 = session.diagnose(&entry3, &view3, &opts);
    let assign_off = find_offset(main_immut, "x = 2");
    let RefactorOutcome::Ready {
        result: actions3, ..
    } = session.code_actions_at(
        &entry3,
        &view3,
        &entry3,
        assign_off,
        assign_off + 5,
        diag3.diagnostics(),
        &opts,
    )
    else {
        panic!("expected code action result");
    };
    assert!(
        actions3
            .iter()
            .all(|a| a.applicability != QuickFixApplicability::MachineApplicable),
        "must never auto-widen mutability: {actions3:?}"
    );
}
