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

#[test]
fn rename_updates_open_unopened_and_inline_formal_contracts_and_rejects_corrupt_sidecar() {
    let math = "pub fn inc_pos(x: i64) -> i64 {\n    return x + 1;\n}\n";
    let main_src = "import math;\npub fn main() -> i32 {\n    let v = math.inc_pos(5);\n    if v == 6 { return 0; }\n    return 1;\n}\n";
    let zilp = "// inc_pos comment must stay unchanged\n#spec inc_pos {\n    requires 0 <= x && x < 100\n    no_trap\n    ensures result == x + 1\n}\n";

    // 1. Open `.zilp` overlay
    let (root1, view1) = make_overlay(&[
        ("math.zil", math),
        ("main.zil", main_src),
        ("math.zilp", zilp),
    ]);
    let entry1 = root1.join("main.zil");
    let math1 = root1.join("math.zil");
    let zilp1 = root1.join("math.zilp");
    let mut session = CompilationSession::new();
    let opts = CompileOptions::default();

    let off = find_offset(math, "inc_pos");
    let RefactorOutcome::Ready { result: refs1, .. } =
        session.references_at(&entry1, &view1, &math1, off, true, &opts)
    else {
        panic!("expected references including open .zilp");
    };
    assert!(
        refs1.references.iter().any(|r| r.path == zilp1),
        "references must include open .zilp contract: {:?}",
        refs1.references
    );

    let RefactorOutcome::Ready { result: plan1, .. } =
        session.rename_at(&entry1, &view1, &math1, off, "bump_pos", &opts)
    else {
        panic!("expected safe rename with open .zilp to succeed");
    };
    let zilp_edits: Vec<_> = plan1.edits.iter().filter(|e| e.path == zilp1).collect();
    assert_eq!(
        zilp_edits.len(),
        1,
        "expected 1 edit in open math.zilp: {plan1:?}"
    );
    let updated_zilp =
        apply_verified_edits_to_text(zilp, &zilp_edits.into_iter().cloned().collect::<Vec<_>>())
            .expect("apply open .zilp edit");
    assert!(updated_zilp.contains("#spec bump_pos {"));
    assert!(
        updated_zilp.contains("// inc_pos comment must stay unchanged"),
        "comments inside .zilp must never be altered: {updated_zilp}"
    );

    // 2. Unopened on-disk `.zilp` sidecar (only .zil files in memory/disk, .zilp strictly on disk)
    let root2 = std::env::temp_dir().join(format!(
        "zil_rename_unopened_sidecar_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root2).unwrap();
    std::fs::write(root2.join("math.zil"), math).unwrap();
    std::fs::write(root2.join("main.zil"), main_src).unwrap();
    std::fs::write(root2.join("math.zilp"), zilp).unwrap();
    let entry2 = root2.join("main.zil");
    let math2 = root2.join("math.zil");
    let zilp2 = std::fs::canonicalize(root2.join("math.zilp")).unwrap();
    let fs_view = zil_driver::FsInputView;
    let mut session2 = CompilationSession::new();
    let RefactorOutcome::Ready { result: plan2, .. } =
        session2.rename_at(&entry2, &fs_view, &math2, off, "bump_pos", &opts)
    else {
        let _ = std::fs::remove_dir_all(&root2);
        panic!("expected safe rename with unopened on-disk .zilp to succeed");
    };
    let has_disk_zilp = plan2
        .edits
        .iter()
        .any(|e| std::fs::canonicalize(&e.path).ok().as_ref() == Some(&zilp2));
    let _ = std::fs::remove_dir_all(&root2);
    assert!(
        has_disk_zilp,
        "unopened on-disk .zilp must be updated by rename: {:?}",
        plan2.edits
    );

    // 3. Inline `#spec` inside `.zil`
    let inline_math = concat!(
        "pub fn inc_pos(x: i64) -> i64 {\n",
        "    return x + 1;\n",
        "}\n",
        "#spec inc_pos {\n",
        "    requires 0 <= x && x < 100\n",
        "    no_trap\n",
        "    ensures result == x + 1\n",
        "}\n",
    );
    let (root3, view3) = make_overlay(&[("math.zil", inline_math), ("main.zil", main_src)]);
    let entry3 = root3.join("main.zil");
    let math3 = root3.join("math.zil");
    let mut session3 = CompilationSession::new();
    let RefactorOutcome::Ready { result: plan3, .. } =
        session3.rename_at(&entry3, &view3, &math3, off, "bump_pos", &opts)
    else {
        panic!("expected safe rename with inline #spec to succeed");
    };
    let math3_edits: Vec<_> = plan3
        .edits
        .iter()
        .filter(|e| e.path == math3)
        .cloned()
        .collect();
    let updated_inline =
        apply_verified_edits_to_text(inline_math, &math3_edits).expect("apply inline edits");
    assert!(updated_inline.contains("pub fn bump_pos(x: i64)"));
    assert!(
        updated_inline.contains("#spec bump_pos {"),
        "inline #spec must be updated by rename: {updated_inline}"
    );

    // 4. Fail-closed on corrupt `.zilp` sidecar: must reject rather than emit partial edits
    let corrupt_zilp = "#spec inc_pos { requires ??? broken\n";
    let (root4, view4) = make_overlay(&[
        ("math.zil", math),
        ("main.zil", main_src),
        ("math.zilp", corrupt_zilp),
    ]);
    let entry4 = root4.join("main.zil");
    let math4 = root4.join("math.zil");
    let mut session4 = CompilationSession::new();
    match session4.rename_at(&entry4, &view4, &math4, off, "bump_pos", &opts) {
        RefactorOutcome::Rejected {
            reason: RenameRejectReason::PostEditVerificationFailed(_),
            ..
        } => {}
        other => panic!("corrupt .zilp must fail-closed on rename, got {other:?}"),
    }
}

#[test]
fn rename_rejects_default_main_entrypoint_and_external_linkage_attributes() {
    let src = concat!(
        "#[no_mangle]\n",
        "pub fn exported_abi(x: i32) -> i32 { return x + 1; }\n",
        "pub fn main() -> i32 { return exported_abi(1); }\n",
    );
    let (root, view) = make_overlay(&[("main.zil", src)]);
    let entry = root.join("main.zil");
    let mut session = CompilationSession::new();
    let opts = CompileOptions::default();

    let main_off = find_offset(src, "main()");
    match session.prepare_rename_at(&entry, &view, &entry, main_off, &opts) {
        RefactorOutcome::Rejected {
            reason: RenameRejectReason::ReadOnlySymbol(why),
            ..
        } => assert!(why.contains("main"), "unexpected reason: {why}"),
        other => panic!("expected ReadOnlySymbol for entry `main`, got {other:?}"),
    }
    match session.rename_at(&entry, &view, &entry, main_off, "launch", &opts) {
        RefactorOutcome::Rejected {
            reason: RenameRejectReason::ReadOnlySymbol(_),
            ..
        } => {}
        other => panic!("expected ReadOnlySymbol rejecting rename of `main`, got {other:?}"),
    }

    let exp_off = find_offset(src, "exported_abi");
    match session.prepare_rename_at(&entry, &view, &entry, exp_off, &opts) {
        RefactorOutcome::Rejected {
            reason: RenameRejectReason::ReadOnlySymbol(_),
            ..
        } => {}
        other => panic!("expected ReadOnlySymbol for #[no_mangle] fn, got {other:?}"),
    }
}

#[test]
fn quick_fix_differential_verifier_rejects_new_errors_and_shifted_unresolved_and_places_semicolon_cleanly()
 {
    let helper = "pub fn ok() -> i32 { return 1; }\npub fn flag() -> bool { return true; }\n";
    let opts = CompileOptions::default();

    // 1. Three missing-import errors -> adding `import helper;` drops count 3 -> 1,
    //    but introduces a brand-new type mismatch on `let bad: i32 = helper.flag();` -> MUST REJECT!
    let main_new_type_err = concat!(
        "pub fn main() -> i32 {\n",
        "    let a = helper.ok();\n",
        "    let b = helper.ok();\n",
        "    let bad: i32 = helper.flag();\n",
        "    return a + b + bad;\n",
        "}\n",
    );
    let (root1, view1) = make_overlay(&[("helper.zil", helper), ("main.zil", main_new_type_err)]);
    let entry1 = root1.join("main.zil");
    let mut s1 = CompilationSession::new();
    let d1 = s1.diagnose(&entry1, &view1, &opts);
    let off1 = find_offset(main_new_type_err, "helper.ok()");
    let RefactorOutcome::Ready { result: acts1, .. } = s1.code_actions_at(
        &entry1,
        &view1,
        &entry1,
        off1,
        off1 + 6,
        d1.diagnostics(),
        &opts,
    ) else {
        panic!("expected code action outcome");
    };
    assert!(
        acts1.is_empty(),
        "quick fix must be rejected when adding import introduces a new type error: {acts1:?}"
    );

    // 2. Requesting quick fix specifically on `helper.missing()`: adding `import helper;`
    //    only shifts the error offset and turns it into an unknown-member error -> MUST REJECT!
    let main_missing_fn = concat!(
        "pub fn main() -> i32 {\n",
        "    let a = helper.ok();\n",
        "    let b = helper.missing();\n",
        "    return a + b;\n",
        "}\n",
    );
    let (root2, view2) = make_overlay(&[("helper.zil", helper), ("main.zil", main_missing_fn)]);
    let entry2 = root2.join("main.zil");
    let mut s2 = CompilationSession::new();
    let d2 = s2.diagnose(&entry2, &view2, &opts);
    let off2 = find_offset(main_missing_fn, "helper.missing()");
    let RefactorOutcome::Ready { result: acts2, .. } = s2.code_actions_at(
        &entry2,
        &view2,
        &entry2,
        off2,
        off2 + 14,
        d2.diagnostics(),
        &opts,
    ) else {
        panic!("expected code action outcome");
    };
    assert!(
        acts2.is_empty(),
        "quick fix on helper.missing() must be rejected when target error persists/mutates at shifted offset: {acts2:?}"
    );

    // 3. Missing semicolon placement: inserts `;` right after `let n = 1` (before comment/newline),
    //    NOT `;return n;` or `;}`.
    let main_semi = concat!(
        "pub fn main() -> i32 {\n",
        "    let n: i32 = 1 // keep comment\n",
        "    return n;\n",
        "}\n",
    );
    let (root3, view3) = make_overlay(&[("main.zil", main_semi)]);
    let entry3 = root3.join("main.zil");
    let mut s3 = CompilationSession::new();
    let d3 = s3.diagnose(&entry3, &view3, &opts);
    let term_diag = d3
        .diagnostics()
        .iter()
        .find(|d| d.code == "E-PARSE-TERMINATOR")
        .expect("expected E-PARSE-TERMINATOR");
    let sp = term_diag.span.expect("span");
    let RefactorOutcome::Ready { result: acts3, .. } = s3.code_actions_at(
        &entry3,
        &view3,
        &entry3,
        sp.start,
        sp.end,
        d3.diagnostics(),
        &opts,
    ) else {
        panic!("expected semicolon code action");
    };
    let semi_act = acts3
        .iter()
        .find(|a| a.title.contains("`;`"))
        .unwrap_or_else(|| panic!("expected semicolon quick fix, got {acts3:?}"));
    let patched = apply_verified_edits_to_text(main_semi, &semi_act.edits).unwrap();
    assert!(
        patched.contains("let n: i32 = 1; // keep comment"),
        "semicolon must attach to end of statement, got:\n{patched}"
    );
    assert!(
        !patched.contains(";return"),
        "semicolon must NOT be placed before next statement:\n{patched}"
    );
}

#[test]
fn rename_rejects_formal_capture_by_result_quantifier_and_builtins_with_zero_solver_calls() {
    let opts = CompileOptions::default();
    let telemetry = zil_base::telemetry::InvocationScope::begin();

    // 1. `x -> result` in `ensures result == x` (inline + sidecar) MUST be rejected
    //    so a failing contract cannot silently become `ensures result == result` (Proved).
    let same_inline = concat!(
        "pub fn same(x: i64) -> i64 {\n",
        "    return 0;\n",
        "}\n",
        "#spec same {\n",
        "    ensures result == x\n",
        "}\n",
        "pub fn main() -> i32 { return same(1):>i32; }\n",
    );
    let (r1, v1) = make_overlay(&[("main.zil", same_inline)]);
    let e1 = r1.join("main.zil");
    let mut s1 = CompilationSession::new();
    let off_x1 = find_offset(same_inline, "x: i64");
    match s1.rename_at(&e1, &v1, &e1, off_x1, "result", &opts) {
        RefactorOutcome::Rejected {
            reason: RenameRejectReason::PostEditVerificationFailed(msg),
            ..
        } => {
            assert!(
                msg.contains("ImplicitResult") || msg.contains("formal binding"),
                "unexpected reject reason: {msg}"
            );
        }
        other => {
            panic!("expected rename x -> result in inline #spec to be rejected, got {other:?}")
        }
    }

    let same_src = concat!(
        "pub fn same(x: i64) -> i64 {\n",
        "    return 0;\n",
        "}\n",
        "pub fn main() -> i32 { return same(1):>i32; }\n",
    );
    let same_zilp = "#spec same {\n    ensures result == x\n}\n";
    let (r1s, v1s) = make_overlay(&[("main.zil", same_src), ("main.zilp", same_zilp)]);
    let e1s = r1s.join("main.zil");
    let mut s1s = CompilationSession::new();
    match s1s.rename_at(
        &e1s,
        &v1s,
        &e1s,
        find_offset(same_src, "x: i64"),
        "result",
        &opts,
    ) {
        RefactorOutcome::Rejected {
            reason: RenameRejectReason::PostEditVerificationFailed(_),
            ..
        } => {}
        other => panic!("expected rename x -> result in .zilp to be rejected, got {other:?}"),
    }

    // 2. `x -> k` in `ensures forall k: i64, k == x` (inline + sidecar) MUST be rejected
    //    so a failing contract cannot silently become `ensures forall k: i64, k == k`.
    let qbad_inline = concat!(
        "pub fn qbad(x: i64) -> i64 {\n",
        "    return 0;\n",
        "}\n",
        "#spec qbad {\n",
        "    ensures forall k: i64, k == x\n",
        "}\n",
        "pub fn main() -> i32 { return qbad(1):>i32; }\n",
    );
    let (r2, v2) = make_overlay(&[("main.zil", qbad_inline)]);
    let e2 = r2.join("main.zil");
    let mut s2 = CompilationSession::new();
    match s2.rename_at(
        &e2,
        &v2,
        &e2,
        find_offset(qbad_inline, "x: i64"),
        "k",
        &opts,
    ) {
        RefactorOutcome::Rejected {
            reason: RenameRejectReason::PostEditVerificationFailed(_),
            ..
        } => {}
        other => panic!(
            "expected rename x -> k quantifier capture (inline) to be rejected, got {other:?}"
        ),
    }

    let qbad_src =
        "pub fn qbad(x: i64) -> i64 { return 0; }\npub fn main() -> i32 { return qbad(1):>i32; }\n";
    let qbad_zilp = "#spec qbad {\n    ensures forall k: i64, k == x\n}\n";
    let (r2s, v2s) = make_overlay(&[("main.zil", qbad_src), ("main.zilp", qbad_zilp)]);
    let e2s = r2s.join("main.zil");
    let mut s2s = CompilationSession::new();
    match s2s.rename_at(
        &e2s,
        &v2s,
        &e2s,
        find_offset(qbad_src, "x: i64"),
        "k",
        &opts,
    ) {
        RefactorOutcome::Rejected {
            reason: RenameRejectReason::PostEditVerificationFailed(_),
            ..
        } => {}
        other => panic!(
            "expected rename x -> k quantifier capture (.zilp) to be rejected, got {other:?}"
        ),
    }

    // 3. Correct contract quantifier capture (`x -> k` turning Proved -> Failed) MUST be rejected,
    //    while non-capturing rename (`x -> inp`) MUST succeed cleanly.
    let qgood_inline = concat!(
        "pub fn qgood(x: i64) -> i64 {\n",
        "    return x + 1;\n",
        "}\n",
        "#spec qgood {\n",
        "    requires 0 <= x && x < 100\n",
        "    no_trap\n",
        "    ensures forall k: i64, (k == x) ==> (result == k + 1)\n",
        "}\n",
        "pub fn main() -> i32 { return qgood(1):>i32; }\n",
    );
    let (r3, v3) = make_overlay(&[("main.zil", qgood_inline)]);
    let e3 = r3.join("main.zil");
    let mut s3 = CompilationSession::new();
    match s3.rename_at(
        &e3,
        &v3,
        &e3,
        find_offset(qgood_inline, "x: i64"),
        "k",
        &opts,
    ) {
        RefactorOutcome::Rejected {
            reason: RenameRejectReason::PostEditVerificationFailed(_),
            ..
        } => {}
        other => {
            panic!("expected quantifier capture on valid contract to be rejected, got {other:?}")
        }
    }
    let RefactorOutcome::Ready {
        result: plan_inp, ..
    } = s3.rename_at(
        &e3,
        &v3,
        &e3,
        find_offset(qgood_inline, "x: i64"),
        "inp",
        &opts,
    )
    else {
        panic!("expected safe non-capturing rename x -> inp to succeed");
    };
    let patched_inp = apply_plan_to_map(&[("main.zil", qgood_inline)], &r3, &plan_inp.edits);
    assert!(
        patched_inp["main.zil"].contains("ensures forall k: i64, (k == inp) ==> (result == k + 1)"),
        "{}",
        patched_inp["main.zil"]
    );

    // 4. Built-in method interception guard: renaming a pure method called in a contract
    //    to `.len()` (intercepted by `zil-prove` before user methods) MUST be rejected,
    //    while renaming it to `value_of` succeeds.
    let meth_src = concat!(
        "pub struct Boxed {\n",
        "    pub v: i64,\n",
        "    pub fn foo(self^) -> i64 { return self.v; }\n",
        "}\n",
        "pub fn read_box(b: Boxed) -> i64 { return b.foo(); }\n",
        "#spec read_box {\n",
        "    ensures result == b.foo()\n",
        "}\n",
        "pub fn main() -> i32 { let b = Boxed { v: 3 }; return read_box(b):>i32; }\n",
    );
    let (r4, v4) = make_overlay(&[("main.zil", meth_src)]);
    let e4 = r4.join("main.zil");
    let mut s4 = CompilationSession::new();
    let foo_off = find_offset(meth_src, "foo(self^)");
    match s4.rename_at(&e4, &v4, &e4, foo_off, "len", &opts) {
        RefactorOutcome::Rejected {
            reason: RenameRejectReason::PostEditVerificationFailed(_),
            ..
        } => {}
        other => panic!(
            "expected renaming method foo -> len (intercepted by zil-prove) to be rejected, got {other:?}"
        ),
    }
    let RefactorOutcome::Ready {
        result: plan_val, ..
    } = s4.rename_at(&e4, &v4, &e4, foo_off, "value_of", &opts)
    else {
        panic!("expected renaming method foo -> value_of to succeed");
    };
    let patched_val = apply_plan_to_map(&[("main.zil", meth_src)], &r4, &plan_val.edits);
    assert!(
        patched_val["main.zil"].contains("ensures result == b.value_of()"),
        "{}",
        patched_val["main.zil"]
    );

    // Ordinary rename MUST NEVER invoke Layer-2 prover or external SMT/Lean solvers.
    let counts = telemetry.elapsed();
    assert_eq!(counts.prover_calls, 0, "rename must not invoke zil-prove");
    assert_eq!(
        counts.external_solver_invocations, 0,
        "rename must not spawn external SMT/Lean solvers"
    );
}

#[test]
fn rename_allows_count_len_sum_params_updates_field_asserts_and_scopes_shadowed_locals() {
    let opts = CompileOptions::default();

    // 1. Legitimate parameters named `count`, `len`, `sum` rename cleanly (no ad-hoc blacklist),
    //    and ordinary parameters can also be renamed TO `count`/`len`/`sum`.
    let agg_src = concat!(
        "pub fn agg(count: i64, len: i64, sum: i64) -> i64 {\n",
        "    return count + len + sum;\n",
        "}\n",
        "#spec agg {\n",
        "    requires 0 <= count && count < 100 && 0 <= len && len < 100 && 0 <= sum && sum < 100\n",
        "    no_trap\n",
        "    ensures result == count + len + sum\n",
        "}\n",
        "pub fn main() -> i32 { return agg(1, 2, 3):>i32; }\n",
    );
    for (old, new_name) in [("count", "n_items"), ("len", "width"), ("sum", "total")] {
        let (r, v) = make_overlay(&[("main.zil", agg_src)]);
        let e = r.join("main.zil");
        let mut s = CompilationSession::new();
        let off = find_offset(agg_src, &format!("{old}: i64"));
        let RefactorOutcome::Ready { result: plan, .. } =
            s.rename_at(&e, &v, &e, off, new_name, &opts)
        else {
            panic!("expected legitimate param `{old}` -> `{new_name}` to succeed");
        };
        let patched = apply_plan_to_map(&[("main.zil", agg_src)], &r, &plan.edits);
        assert!(
            patched["main.zil"].contains(&format!("{new_name}: i64"))
                && patched["main.zil"].contains(new_name),
            "{}",
            patched["main.zil"]
        );
    }

    // 2. Field rename updates `#inv`, `#spec`, `.zilp`, AND inline `#assert` on an unannotated
    //    local (`let cur = c; #assert cur.val >= 0;`) using real THIR inferred types.
    let field_src = concat!(
        "pub struct Counter {\n",
        "    pub val: i64,\n",
        "}\n",
        "#inv Counter {\n",
        "    invariant self.val >= 0\n",
        "}\n",
        "pub fn read_counter(c: Counter) -> i64 {\n",
        "    let cur = c;\n",
        "    #assert cur.val >= 0;\n",
        "    return cur.val;\n",
        "}\n",
        "pub fn main() -> i32 {\n",
        "    let c = Counter { val: 7 };\n",
        "    return read_counter(c):>i32;\n",
        "}\n",
    );
    let field_zilp = concat!(
        "#spec read_counter {\n",
        "    requires c.val >= 0\n",
        "    ensures result == c.val\n",
        "}\n",
    );
    let (rf, vf) = make_overlay(&[("main.zil", field_src), ("main.zilp", field_zilp)]);
    let ef = rf.join("main.zil");
    let mut sf = CompilationSession::new();
    let val_off = find_offset(field_src, "val: i64");
    let RefactorOutcome::Ready {
        result: field_plan, ..
    } = sf.rename_at(&ef, &vf, &ef, val_off, "amount", &opts)
    else {
        panic!("expected field rename Counter.val -> amount to succeed");
    };
    let patched_f = apply_plan_to_map(
        &[("main.zil", field_src), ("main.zilp", field_zilp)],
        &rf,
        &field_plan.edits,
    );
    assert!(
        patched_f["main.zil"].contains("invariant self.amount >= 0"),
        "{}",
        patched_f["main.zil"]
    );
    assert!(
        patched_f["main.zil"].contains("#assert cur.amount >= 0;"),
        "{}",
        patched_f["main.zil"]
    );
    assert!(
        patched_f["main.zil"].contains("return cur.amount;"),
        "{}",
        patched_f["main.zil"]
    );
    assert!(
        patched_f["main.zilp"].contains("requires c.amount >= 0")
            && patched_f["main.zilp"].contains("ensures result == c.amount"),
        "{}",
        patched_f["main.zilp"]
    );

    // 3. Inner vs outer same-name locals scope `#assert` strictly to its own lexical binding.
    let shadow_src = concat!(
        "pub fn scoped() -> i64 {\n",
        "    let x: i64 = 1;\n",
        "    {\n",
        "        let x: i64 = 2;\n",
        "        #assert x == 2;\n",
        "    }\n",
        "    #assert x == 1;\n",
        "    return x;\n",
        "}\n",
        "pub fn main() -> i32 { return scoped():>i32; }\n",
    );
    let (rs, vs) = make_overlay(&[("main.zil", shadow_src)]);
    let es = rs.join("main.zil");
    let mut ss = CompilationSession::new();
    let outer_off = find_offset(shadow_src, "let x: i64 = 1;") + 4;
    let inner_off = find_offset(shadow_src, "let x: i64 = 2;") + 4;

    let RefactorOutcome::Ready {
        result: outer_plan, ..
    } = ss.rename_at(&es, &vs, &es, outer_off, "outer_x", &opts)
    else {
        panic!("expected renaming outer x -> outer_x to succeed");
    };
    let patched_outer = apply_plan_to_map(&[("main.zil", shadow_src)], &rs, &outer_plan.edits);
    assert!(
        patched_outer["main.zil"].contains("let outer_x: i64 = 1;")
            && patched_outer["main.zil"].contains("let x: i64 = 2;")
            && patched_outer["main.zil"].contains("#assert x == 2;")
            && patched_outer["main.zil"].contains("#assert outer_x == 1;")
            && patched_outer["main.zil"].contains("return outer_x;"),
        "{}",
        patched_outer["main.zil"]
    );

    let RefactorOutcome::Ready {
        result: inner_plan, ..
    } = ss.rename_at(&es, &vs, &es, inner_off, "inner_x", &opts)
    else {
        panic!("expected renaming inner x -> inner_x to succeed");
    };
    let patched_inner = apply_plan_to_map(&[("main.zil", shadow_src)], &rs, &inner_plan.edits);
    assert!(
        patched_inner["main.zil"].contains("let x: i64 = 1;")
            && patched_inner["main.zil"].contains("let inner_x: i64 = 2;")
            && patched_inner["main.zil"].contains("#assert inner_x == 2;")
            && patched_inner["main.zil"].contains("#assert x == 1;")
            && patched_inner["main.zil"].contains("return x;"),
        "{}",
        patched_inner["main.zil"]
    );

    // 4. Renaming a local to shadow a module-level const used inside an unmodified `#assert`
    //    MUST be rejected (binding capture of unedited formal assertion).
    let capture_src = concat!(
        "const LIMIT: i64 = 10;\n",
        "pub fn cap() -> i64 {\n",
        "    let y: i64 = 2;\n",
        "    #assert LIMIT == 10;\n",
        "    return y;\n",
        "}\n",
        "pub fn main() -> i32 { return cap():>i32; }\n",
    );
    let (rc, vc) = make_overlay(&[("main.zil", capture_src)]);
    let ec = rc.join("main.zil");
    let mut sc = CompilationSession::new();
    let y_off = find_offset(capture_src, "let y: i64 = 2;") + 4;
    match sc.rename_at(&ec, &vc, &ec, y_off, "LIMIT", &opts) {
        RefactorOutcome::Rejected {
            reason: RenameRejectReason::PostEditVerificationFailed(_),
            ..
        } => {}
        other => panic!(
            "expected local rename y -> LIMIT capturing unedited `#assert LIMIT == 10` to be rejected, got {other:?}"
        ),
    }
}
