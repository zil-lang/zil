//! End-to-end native, incremental, fidelity, and IDE semantic tests for
//! canonical module identity across multi-package ZIL projects (Issue #334).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use zil_base::{FileId, ModuleId, ResultCategory, SourceUnit};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, DiagnosticOutcome, NativeBackend,
    Optimization, OverlayEntry, OverlayInputView, ProjectManifest, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "zil-mod-identity-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_file(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(&path, text).expect("write file");
}

fn write_package(root: &Path, name: &str, entry: &str, deps: &[(&str, &str)]) {
    let mut lines = vec!["[package]".to_string(), format!("root = \"{entry}\"")];
    if !deps.is_empty() {
        lines.push("[dependencies]".to_string());
        for (alias, rel_path) in deps {
            lines.push(format!("{alias} = \"{rel_path}\""));
        }
    }
    write_file(
        root,
        &format!("{name}/Zil.toml"),
        &(lines.join("\n") + "\n"),
    );
}

fn backend_configs() -> Vec<(&'static str, NativeBackend, Optimization)> {
    let mut configs = vec![("clang-o0", NativeBackend::Clang, Optimization::O0)];
    if cfg!(feature = "llvm-api") {
        configs.push(("llvmapi-o0", NativeBackend::LlvmApi, Optimization::O0));
    }
    configs
}

fn build_and_run_project(app_dir: &Path, label: &str, expected_exit: i32) {
    let manifest = Arc::new(
        ProjectManifest::open(&app_dir.join("Zil.toml"), &CompileOptions::default().limits)
            .unwrap_or_else(|e| panic!("ProjectManifest::open({label}) failed: {e:?}")),
    );
    manifest
        .write_lock()
        .unwrap_or_else(|e| panic!("write_lock({label}) failed: {e:?}"));
    manifest
        .check_lock()
        .unwrap_or_else(|e| panic!("check_lock({label}) failed: {e:?}"));

    // 1. Verify stage check.
    let mut check_session = CompilationSession::new();
    let check_opts = CompileOptions {
        stop_after: Stage::Verify,
        project: Some(Arc::clone(&manifest)),
        ..CompileOptions::default()
    };
    let check_report = check_session.compile_path(&manifest.entry, &check_opts);
    assert_eq!(
        check_report.status,
        ResultCategory::Success,
        "{label} verify failed: {:?}",
        check_report.diagnostics
    );
    assert_eq!(check_report.verification_runs, 1);

    // 2. Native build & run on every active backend.
    for (cfg_label, backend, opt) in backend_configs() {
        let exe = app_dir.parent().expect("app parent").join(format!(
            "{label}_{cfg_label}{}",
            std::env::consts::EXE_SUFFIX
        ));
        let mut session = CompilationSession::new();
        let opts = CompileOptions {
            stop_after: Stage::Build,
            optimization: opt,
            backend,
            output: Some(exe.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            project: Some(Arc::clone(&manifest)),
            ..CompileOptions::default()
        };
        let report = session.compile_path(&manifest.entry, &opts);
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "{label} ({cfg_label}) build failed: {:?}",
            report.diagnostics
        );
        let status = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .status()
            .unwrap_or_else(|e| panic!("run {label} ({cfg_label}): {e}"));
        assert_eq!(
            status.code(),
            Some(expected_exit),
            "{label} ({cfg_label}) exited with {:?}, expected {expected_exit}",
            status.code()
        );
    }
}

/// Case 1: All 5 reproducer cases from Issue #334 (`names`, `reversed`, `distinct`,
/// `diamond`, `normalized`): check + native build + run exit 0.
#[test]
fn cross_package_module_identity_and_diamond_dedup_native() {
    for case in ["names", "reversed", "distinct", "diamond", "normalized"] {
        let root = temp_dir(case);
        if matches!(case, "diamond" | "normalized") {
            write_package(
                &root,
                "app",
                "main.zil",
                &[("base", "../base"), ("ui", "../ui")],
            );
            write_package(&root, "ui", "lib.zil", &[("base", "../base")]);
            write_package(&root, "base", "lib.zil", &[]);
            write_file(&root, "base/lib.zil", "pub struct RootId { pub id: i32 }\n");
            let target = if case == "diamond" {
                "base.lib"
            } else {
                "base"
            };
            write_file(
                &root,
                "ui/lib.zil",
                &format!("import {target} as abi;\npub fn take(x: abi.RootId) -> i32 {{ x.id }}\n"),
            );
            write_file(
                &root,
                "app/main.zil",
                "import base;\nimport ui;\nfn main() -> i32 { ui.take(base.RootId { id: 0 }) }\n",
            );
        } else {
            write_package(&root, "app", "main.zil", &[("a", "../a"), ("b", "../b")]);
            for (name, result) in [("a", 1), ("b", 2)] {
                write_package(&root, name, "lib.zil", &[]);
                let rename = case == "distinct" && name == "b";
                let module = if rename { "other" } else { "detail" };
                write_file(
                    &root,
                    &format!("{name}/{module}.zil"),
                    &format!("pub fn value() -> i32 {{ {result} }}\n"),
                );
                let import_clause = if rename { "other as detail" } else { "detail" };
                write_file(
                    &root,
                    &format!("{name}/lib.zil"),
                    &format!("import {import_clause};\npub fn get() -> i32 {{ detail.value() }}\n"),
                );
            }
            let order = if case == "reversed" {
                ["b", "a"]
            } else {
                ["a", "b"]
            };
            write_file(
                &root,
                "app/main.zil",
                &format!(
                    "import {};\nimport {};\nfn main() -> i32 {{ if a.get() == 1 && b.get() == 2 {{ 0 }} else {{ a.get() * 10 + b.get() }} }}\n",
                    order[0], order[1]
                ),
            );
        }
        build_and_run_project(&root.join("app"), case, 0);
        let _ = fs::remove_dir_all(&root);
    }
}

/// Case 2: Cross-package same-name modules (`a/detail.zil`, `b/detail.zil`) with
/// structs, traits, impls, `dyn Trait`, and `comptime` constants — stressing
/// `zil-typeck`, `zil-check::fidelity`, `zil-check::ct_original`, and codegen.
#[test]
fn cross_package_same_name_structs_traits_dyn_and_comptime_native() {
    let root = temp_dir("traits_dyn_ct");
    write_package(&root, "app", "main.zil", &[("a", "../a"), ("b", "../b")]);
    write_package(&root, "a", "lib.zil", &[]);
    write_package(&root, "b", "lib.zil", &[]);

    write_file(
        &root,
        "a/detail.zil",
        r#"
pub const BASE: i32 = 10;

pub trait Eval {
    fn score(self: Self^) -> i32;
}

pub struct Item {
    pub x: i32,
}

impl Eval for Item {
    fn score(self: Self^) -> i32 {
        return self.x + #(BASE);
    }
}
"#,
    );
    write_file(
        &root,
        "a/lib.zil",
        r#"
import detail;

pub fn eval_dyn(v: i32) -> i32 {
    let item = detail.Item { x: v };
    let d: dyn detail.Eval^ = item^;
    return d.score();
}
"#,
    );

    write_file(
        &root,
        "b/detail.zil",
        r#"
pub const BASE: i32 = 200;

pub trait Eval {
    fn score(self: Self^) -> i32;
}

pub struct Item {
    pub x: i32,
}

impl Eval for Item {
    fn score(self: Self^) -> i32 {
        return self.x * 2 + #(BASE);
    }
}
"#,
    );
    write_file(
        &root,
        "b/lib.zil",
        r#"
import detail;

pub fn eval_dyn(v: i32) -> i32 {
    let item = detail.Item { x: v };
    let d: dyn detail.Eval^ = item^;
    return d.score();
}
"#,
    );

    write_file(
        &root,
        "app/main.zil",
        r#"
import b;
import a;

fn main() -> i32 {
    let ra = a.eval_dyn(5);
    let rb = b.eval_dyn(5);
    if ra == 15 && rb == 210 {
        return 0;
    }
    return 1;
}
"#,
    );

    build_and_run_project(&root.join("app"), "traits_dyn_ct", 0);
    let _ = fs::remove_dir_all(&root);
}

/// Case 3: Diamond import with DIFFERENT dependency alias names in `Zil.toml`
/// (`app` calls it `base`, `ui` calls it `core_base`) in BOTH import orders,
/// including a cross-package trait impl + `dyn` dispatch over the shared type.
#[test]
fn diamond_different_manifest_aliases_both_orders_native() {
    for reverse_order in [false, true] {
        let label = if reverse_order {
            "diamond_alias_rev"
        } else {
            "diamond_alias_fwd"
        };
        let root = temp_dir(label);
        write_package(
            &root,
            "app",
            "main.zil",
            &[("base", "../base"), ("ui", "../ui")],
        );
        write_package(&root, "ui", "lib.zil", &[("core_base", "../base")]);
        write_package(&root, "base", "lib.zil", &[]);

        write_file(
            &root,
            "base/lib.zil",
            r#"
pub struct RootId {
    pub id: i32,
}

pub trait Extract {
    fn get_id(self: Self^) -> i32;
}
"#,
        );
        write_file(
            &root,
            "ui/lib.zil",
            r#"
import core_base.lib as abi;

impl abi.Extract for abi.RootId {
    fn get_id(self: Self^) -> i32 {
        return self.id + 7;
    }
}

pub fn take_and_dispatch(x: abi.RootId) -> i32 {
    let d: dyn abi.Extract^ = x^;
    return d.get_id();
}
"#,
        );
        let imports = if reverse_order {
            "import ui;\nimport base;\n"
        } else {
            "import base;\nimport ui;\n"
        };
        write_file(
            &root,
            "app/main.zil",
            &format!(
                "{imports}fn main() -> i32 {{ let v = ui.take_and_dispatch(base.RootId {{ id: 35 }}); if v == 42 {{ 0 }} else {{ v }} }}\n"
            ),
        );

        build_and_run_project(&root.join("app"), label, 0);
        let _ = fs::remove_dir_all(&root);
    }
}

/// Case 4: Root entry file re-imported by a submodule deduplicates to `ModuleId(0)`
/// so types defined in `main.zil` have a single nominal identity everywhere.
#[test]
fn root_file_reimported_deduplicates_to_module_zero_native() {
    let root = temp_dir("reimport_root");
    write_package(&root, "app", "main.zil", &[]);

    write_file(
        &root,
        "app/helper.zil",
        r#"
import main as root_mod;

pub fn unwrap_token(tok: root_mod.Token) -> i32 {
    return tok.code;
}
"#,
    );
    write_file(
        &root,
        "app/main.zil",
        r#"
import helper;

pub struct Token {
    pub code: i32,
}

fn main() -> i32 {
    let t = Token { code: 0 };
    return helper.unwrap_token(t);
}
"#,
    );

    build_and_run_project(&root.join("app"), "reimport_root", 0);
    let _ = fs::remove_dir_all(&root);
}

/// Case 5: Resident `CompilationSession` incremental edit in `a/detail.zil` does NOT
/// mis-reuse or corrupt `b/detail.zil`, and produces exact runtime results after
/// editing `a/detail.zil` (and also verifies `diagnose` + `OverlayInputView`).
#[test]
fn incremental_session_edit_in_a_detail_does_not_corrupt_b_detail() {
    let root = temp_dir("inc_session_edit");
    write_package(&root, "app", "main.zil", &[("a", "../a"), ("b", "../b")]);
    write_package(&root, "a", "lib.zil", &[]);
    write_package(&root, "b", "lib.zil", &[]);

    write_file(&root, "a/detail.zil", "pub fn value() -> i32 { 1 }\n");
    write_file(
        &root,
        "a/lib.zil",
        "import detail;\npub fn get() -> i32 { detail.value() }\n",
    );
    write_file(&root, "b/detail.zil", "pub fn value() -> i32 { 2 }\n");
    write_file(
        &root,
        "b/lib.zil",
        "import detail;\npub fn get() -> i32 { detail.value() }\n",
    );
    write_file(
        &root,
        "app/main.zil",
        "import a;\nimport b;\nfn main() -> i32 { a.get() * 10 + b.get() }\n",
    );

    let app_manifest_path = root.join("app/Zil.toml");
    let main_path = root.join("app/main.zil");
    let a_detail_path = root.join("a/detail.zil");
    let exe_v1 = root.join(format!("inc_v1{}", std::env::consts::EXE_SUFFIX));
    let exe_v2 = root.join(format!("inc_v2{}", std::env::consts::EXE_SUFFIX));

    let mut session = CompilationSession::new();
    let manifest_v1 = Arc::new(
        ProjectManifest::open(&app_manifest_path, &CompileOptions::default().limits)
            .expect("open v1 manifest"),
    );
    let r1 = session.compile_path(
        &main_path,
        &CompileOptions {
            stop_after: Stage::Build,
            backend: NativeBackend::Clang,
            optimization: Optimization::O0,
            output: Some(exe_v1.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            project: Some(Arc::clone(&manifest_v1)),
            ..CompileOptions::default()
        },
    );
    assert_eq!(r1.status, ResultCategory::Success, "{:?}", r1.diagnostics);
    let code1 = Command::new(&exe_v1).status().expect("run v1").code();
    assert_eq!(code1, Some(12), "v1 expected 1*10 + 2 = 12");

    // Edit `a/detail.zil` from 1 -> 4 while reusing the exact same resident `CompilationSession`.
    write_file(&root, "a/detail.zil", "pub fn value() -> i32 { 4 }\n");
    let manifest_v2 = Arc::new(
        ProjectManifest::open(&app_manifest_path, &CompileOptions::default().limits)
            .expect("open v2 manifest"),
    );
    let r2 = session.compile_path(
        &main_path,
        &CompileOptions {
            stop_after: Stage::Build,
            backend: NativeBackend::Clang,
            optimization: Optimization::O0,
            output: Some(exe_v2.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            project: Some(Arc::clone(&manifest_v2)),
            ..CompileOptions::default()
        },
    );
    assert_eq!(r2.status, ResultCategory::Success, "{:?}", r2.diagnostics);
    let code2 = Command::new(&exe_v2).status().expect("run v2").code();
    assert_eq!(code2, Some(42), "v2 expected 4*10 + 2 = 42");

    // Overlay edit in `a/detail.zil` returning `bool` must trigger type error ONLY in `a`,
    // while `b/detail.zil` stays untouched.
    let bad_view = OverlayInputView::with_disk_fallback(
        2,
        [(
            a_detail_path.clone(),
            OverlayEntry::text("pub fn value() -> bool { true }\n", Some(2)),
        )],
    );
    let diag_opts = CompileOptions {
        stop_after: Stage::Verify,
        project: Some(Arc::clone(&manifest_v2)),
        ..CompileOptions::default()
    };
    let d_bad = session.diagnose(&main_path, &bad_view, &diag_opts);
    assert_eq!(
        d_bad.outcome,
        DiagnosticOutcome::SemanticReject,
        "editing a/detail.zil to return bool must fail typecheck"
    );

    // Restoring `a/detail.zil` via overlay returns to clean Success.
    let good_view = OverlayInputView::with_disk_fallback(
        3,
        [(
            a_detail_path,
            OverlayEntry::text("pub fn value() -> i32 { 7 }\n", Some(3)),
        )],
    );
    let d_good = session.diagnose(&main_path, &good_view, &diag_opts);
    assert_eq!(
        d_good.outcome,
        DiagnosticOutcome::Success,
        "restored a/detail.zil must succeed: {:?}",
        d_good.diagnostics()
    );

    let _ = fs::remove_dir_all(&root);
}

/// Case 6: Negative counterexample: genuinely distinct `struct RootId` in two
/// different packages `a/detail.zil` and `b/detail.zil` MUST be rejected as a
/// nominal type mismatch.
#[test]
fn distinct_packages_same_struct_name_rejected_as_type_mismatch() {
    let root = temp_dir("distinct_rootid_reject");
    write_package(&root, "app", "main.zil", &[("a", "../a"), ("b", "../b")]);
    write_package(&root, "a", "lib.zil", &[]);
    write_package(&root, "b", "lib.zil", &[]);

    write_file(&root, "a/detail.zil", "pub struct RootId { pub id: i32 }\n");
    write_file(
        &root,
        "a/lib.zil",
        "import detail;\npub fn make() -> detail.RootId { detail.RootId { id: 1 } }\n",
    );
    write_file(&root, "b/detail.zil", "pub struct RootId { pub id: i32 }\n");
    write_file(
        &root,
        "b/lib.zil",
        "import detail;\npub fn take(x: detail.RootId) -> i32 { x.id }\n",
    );
    write_file(
        &root,
        "app/main.zil",
        "import a;\nimport b;\nfn main() -> i32 { b.take(a.make()) }\n",
    );

    let manifest = Arc::new(
        ProjectManifest::open(
            &root.join("app/Zil.toml"),
            &CompileOptions::default().limits,
        )
        .expect("open manifest"),
    );
    let mut session = CompilationSession::new();
    let report = session.compile_path(
        &manifest.entry,
        &CompileOptions {
            stop_after: Stage::Verify,
            project: Some(Arc::clone(&manifest)),
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        report.status,
        ResultCategory::SafeReject,
        "distinct a.detail.RootId vs b.detail.RootId MUST be rejected"
    );
    let rendered = report
        .diagnostics
        .iter()
        .map(|d| d.message.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        rendered.contains("a.detail.RootId") && rendered.contains("b.detail.RootId"),
        "expected diagnostic mentioning both a.detail.RootId and b.detail.RootId, got:\n{rendered}"
    );

    let _ = fs::remove_dir_all(&root);
}

/// Case 7: Transitive dependencies sharing the same alias and folder basename
/// (`v1/util` vs `v2/util`) AND colliding with a root-local `app/util.zil`
/// remain completely isolated and deterministic.
#[test]
fn transitive_same_name_deps_and_root_local_module_no_collision_native() {
    let root = temp_dir("transitive_collision");
    write_package(&root, "app", "main.zil", &[("a", "../a"), ("b", "../b")]);
    write_package(&root, "a", "lib.zil", &[("util", "../v1/util")]);
    write_package(&root, "b", "lib.zil", &[("util", "../v2/util")]);
    write_package(&root, "v1/util", "lib.zil", &[]);
    write_package(&root, "v2/util", "lib.zil", &[]);

    write_file(&root, "app/util.zil", "pub fn id() -> i32 { 100 }\n");
    write_file(&root, "v1/util/lib.zil", "pub fn id() -> i32 { 10 }\n");
    write_file(&root, "v2/util/lib.zil", "pub fn id() -> i32 { 1 }\n");
    write_file(
        &root,
        "a/lib.zil",
        "import util;\npub fn get() -> i32 { util.id() }\n",
    );
    write_file(
        &root,
        "b/lib.zil",
        "import util;\npub fn get() -> i32 { util.id() }\n",
    );
    write_file(
        &root,
        "app/main.zil",
        "import b;\nimport a;\nimport util;\nfn main() -> i32 { let total = util.id() + a.get() + b.get(); if total == 111 { 0 } else { total } }\n",
    );

    build_and_run_project(&root.join("app"), "transitive_collision", 0);
    let _ = fs::remove_dir_all(&root);
}

/// Case 8: Fail-closed verification in `zil_check::check_fidelity_with_imports`:
/// forging an extra alias, omitting an AST import, or targeting a nonexistent
/// module path MUST be rejected.
#[test]
fn fidelity_with_imports_fails_closed_on_forged_or_missing_edges() {
    let main_src = "import detail;\nfn main() -> i32 { detail.v() }\n";
    let detail_src = "pub fn v() -> i32 { 0 }\n";
    let main_ast = zil_syntax::parse(&SourceUnit::new(
        FileId(0),
        ModuleId(0),
        "main.zil",
        main_src,
    ))
    .into_result()
    .expect("parse main");
    let detail_ast = zil_syntax::parse(&SourceUnit::new(
        FileId(1),
        ModuleId(1),
        "a/detail.zil",
        detail_src,
    ))
    .into_result()
    .expect("parse detail");

    let edges = [zil_typeck::ResolvedImportEdge {
        alias: "detail".to_string(),
        written_path: "detail".to_string(),
        target: 1,
    }];
    let inputs = [
        zil_typeck::ModuleInput {
            path: String::new(),
            ast: &main_ast,
            resolved_imports: Some(&edges),
        },
        zil_typeck::ModuleInput {
            path: "a.detail".to_string(),
            ast: &detail_ast,
            resolved_imports: Some(&[]),
        },
    ];
    let lowered = zil_typeck::lower_program(&inputs, zil_typeck::Limits::default(), None)
        .expect("lower with explicit resolved_imports");
    let sources: Vec<(&str, &zil_syntax::ast::Module)> =
        vec![("", &main_ast), ("a.detail", &detail_ast)];

    // Honest validated import mapping passes.
    let honest_main: &[(&str, &str)] = &[("detail", "a.detail")];
    let empty: &[(&str, &str)] = &[];
    zil_check::check_fidelity_with_imports(
        &lowered.module,
        &lowered.source_map,
        &sources,
        &[honest_main, empty],
    )
    .expect("honest resolved imports must pass fidelity");

    // Attack A: omit AST import edge.
    assert!(
        zil_check::check_fidelity_with_imports(
            &lowered.module,
            &lowered.source_map,
            &sources,
            &[empty, empty],
        )
        .is_err(),
        "omitting an AST import must fail closed"
    );

    // Attack B: map alias to nonexistent module path.
    let fake_target: &[(&str, &str)] = &[("detail", "ghost.mod")];
    assert!(
        zil_check::check_fidelity_with_imports(
            &lowered.module,
            &lowered.source_map,
            &sources,
            &[fake_target, empty],
        )
        .is_err(),
        "nonexistent target module path must fail closed"
    );

    // Attack C: inject an unreferenced alias not in AST.
    let extra_alias: &[(&str, &str)] = &[("detail", "a.detail"), ("forged", "a.detail")];
    assert!(
        zil_check::check_fidelity_with_imports(
            &lowered.module,
            &lowered.source_map,
            &sources,
            &[extra_alias, empty],
        )
        .is_err(),
        "extra forged alias must fail closed"
    );
}

#[cfg(feature = "ide")]
#[test]
fn ide_semantic_query_resolves_cross_package_same_name_and_diamond_cleanly() {
    use zil_driver::{SemanticQueryOptions, SemanticQueryOutcome, SemanticQueryStatus};

    // Case A: cross-package same-name `a/detail.zil` and `b/detail.zil` via semantic_query_snapshot.
    let root = temp_dir("ide_sem_query");
    write_package(&root, "app", "main.zil", &[("a", "../a"), ("b", "../b")]);
    write_package(&root, "a", "lib.zil", &[]);
    write_package(&root, "b", "lib.zil", &[]);
    write_file(&root, "a/detail.zil", "pub fn value() -> i32 { 1 }\n");
    write_file(
        &root,
        "a/lib.zil",
        "import detail;\npub fn get() -> i32 { detail.value() }\n",
    );
    write_file(&root, "b/detail.zil", "pub fn value() -> i64 { 2 }\n");
    write_file(
        &root,
        "b/lib.zil",
        "import detail;\npub fn get() -> i64 { detail.value() }\n",
    );
    write_file(
        &root,
        "app/main.zil",
        "import a;\nimport b;\nfn main() -> i32 { a.get() + i32(b.get()) }\n",
    );

    let manifest = Arc::new(
        ProjectManifest::open(
            &root.join("app/Zil.toml"),
            &CompileOptions::default().limits,
        )
        .expect("open manifest"),
    );
    let view = OverlayInputView::with_disk_fallback(1, []);
    let opts = SemanticQueryOptions {
        compile: CompileOptions {
            stop_after: Stage::Verify,
            project: Some(Arc::clone(&manifest)),
            ..CompileOptions::default()
        },
        verify: false,
    };
    let mut session = CompilationSession::new();
    match session.semantic_query_snapshot(&manifest.entry, &view, &opts) {
        SemanticQueryOutcome::Ready { snapshot: snap, .. } => {
            assert_eq!(
                snap.status,
                SemanticQueryStatus::TypedUnverified,
                "semantic_query must typecheck cleanly when a/detail returns i32 and b/detail returns i64: {:?}",
                snap.diagnostics
            );
            assert!(snap.diagnostics.is_empty(), "{:?}", snap.diagnostics);
            let paths: std::collections::BTreeSet<&str> = snap
                .sources
                .values()
                .map(|s| s.logical_path.as_str())
                .collect();
            assert!(
                paths.contains("a.detail") && paths.contains("b.detail"),
                "expected canonical logical_paths a.detail and b.detail, got {paths:?}"
            );
        }
        other => panic!("expected Ready semantic snapshot, got {other:?}"),
    }
    let _ = fs::remove_dir_all(&root);

    // Case B: diamond import (`base` vs `base.lib as abi`) via semantic_query_snapshot.
    let droot = temp_dir("ide_sem_query_diamond");
    write_package(
        &droot,
        "app",
        "main.zil",
        &[("base", "../base"), ("ui", "../ui")],
    );
    write_package(&droot, "ui", "lib.zil", &[("core_base", "../base")]);
    write_package(&droot, "base", "lib.zil", &[]);
    write_file(
        &droot,
        "base/lib.zil",
        "pub struct RootId { pub id: i32 }\n",
    );
    write_file(
        &droot,
        "ui/lib.zil",
        "import core_base.lib as abi;\npub fn take(x: abi.RootId) -> i32 { x.id }\n",
    );
    write_file(
        &droot,
        "app/main.zil",
        "import ui;\nimport base;\nfn main() -> i32 { ui.take(base.RootId { id: 0 }) }\n",
    );
    let dmanifest = Arc::new(
        ProjectManifest::open(
            &droot.join("app/Zil.toml"),
            &CompileOptions::default().limits,
        )
        .expect("open diamond manifest"),
    );
    let dview = OverlayInputView::with_disk_fallback(1, []);
    let dopts = SemanticQueryOptions {
        compile: CompileOptions {
            stop_after: Stage::Verify,
            project: Some(Arc::clone(&dmanifest)),
            ..CompileOptions::default()
        },
        verify: false,
    };
    let mut dsession = CompilationSession::new();
    match dsession.semantic_query_snapshot(&dmanifest.entry, &dview, &dopts) {
        SemanticQueryOutcome::Ready { snapshot: snap, .. } => {
            assert_eq!(
                snap.status,
                SemanticQueryStatus::TypedUnverified,
                "diamond semantic_query must typecheck cleanly: {:?}",
                snap.diagnostics
            );
            assert!(snap.diagnostics.is_empty(), "{:?}", snap.diagnostics);
            assert_eq!(
                snap.sources.len(),
                3,
                "base/lib.zil must be loaded once (app, ui, base), got {:?}",
                snap.sources
                    .values()
                    .map(|s| (&s.logical_path, &s.path))
                    .collect::<Vec<_>>()
            );
        }
        other => panic!("expected Ready diamond semantic snapshot, got {other:?}"),
    }
    let _ = fs::remove_dir_all(&droot);
}
