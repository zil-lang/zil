//! End-to-end dual-backend (O0/O2) native execution, independent Verify (`zil-check`),
//! multi-package (`Zil.toml`), lexical hygiene, and `--semantic-cache` invalidation
//! tests for GitHub Issue #349:
//! resolving struct field default expressions in the struct's defining module scope.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use zil_base::ResultCategory;
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization,
    ProjectManifest, Stage,
};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(name: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "zil-struct-defaults-{name}-{}-{seq}",
        std::process::id()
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
    let mut configs = vec![
        ("clang-o0", NativeBackend::Clang, Optimization::O0),
        ("clang-o2", NativeBackend::Clang, Optimization::O2),
    ];
    if cfg!(feature = "llvm-api") {
        configs.push(("llvmapi-o0", NativeBackend::LlvmApi, Optimization::O0));
        configs.push(("llvmapi-o2", NativeBackend::LlvmApi, Optimization::O2));
    }
    configs
}

fn open_manifest(app_dir: &Path, label: &str) -> Arc<ProjectManifest> {
    let manifest = Arc::new(
        ProjectManifest::open(&app_dir.join("Zil.toml"), &CompileOptions::default().limits)
            .unwrap_or_else(|e| panic!("ProjectManifest::open({label}) failed: {e:?}")),
    );
    manifest
        .write_lock()
        .unwrap_or_else(|e| panic!("write_lock({label}) failed: {e:?}"));
    manifest
}

fn build_and_run_project_o0_o2(app_dir: &Path, label: &str, expected_exit: i32) {
    let manifest = open_manifest(app_dir, label);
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
            "build failed for {label} ({cfg_label}): {:?}",
            report.diagnostics
        );
        assert_eq!(
            report.verification_runs, 1,
            "expected independent Verify run for {label} ({cfg_label})"
        );
        let out = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
        assert!(
            out.stderr.is_empty(),
            "unexpected stderr for {label} ({cfg_label}): {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            out.status.code(),
            Some(expected_exit),
            "unexpected exit code for {label} ({cfg_label})"
        );
    }
}

fn verify_project_rejected(app_dir: &Path, label: &str, expected_code: &str) {
    let manifest = open_manifest(app_dir, label);
    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        project: Some(Arc::clone(&manifest)),
        ..CompileOptions::default()
    };
    let report = session.compile_path(&manifest.entry, &opts);
    assert_eq!(
        report.status,
        ResultCategory::SafeReject,
        "expected SafeReject for {label}, got {:?}: {:?}",
        report.status,
        report.diagnostics
    );
    assert!(
        report.diagnostics.iter().any(|d| d.code == expected_code),
        "expected diagnostic `{expected_code}` for {label}, got: {:?}",
        report.diagnostics
    );
}

#[test]
fn issue_349_cross_package_struct_defaults_and_hygiene_native_o0_o2() {
    let root = temp_dir("issue349-pos");
    write_package(&root, "pkg_c", "lib.zil", &[]);
    write_package(&root, "pkg_a", "lib.zil", &[("pkg_c", "../pkg_c")]);
    write_package(&root, "app", "main.zil", &[("pkg_a", "../pkg_a")]);

    write_file(
        &root,
        "pkg_c/lib.zil",
        r#"
pub fn bonus() -> i32 { return 5; }
"#,
    );

    write_file(
        &root,
        "pkg_a/lib.zil",
        r#"
import pkg_c;

const BIAS: i32 = 10;

fn free_val() -> i32 { return 3; }

pub struct Helper {
    pub v: i32,
}
impl Helper {
    pub fn zero() -> Helper { return Helper { v: 0 }; }
    pub fn four() -> Helper { return Helper { v: 4 }; }
}

pub struct Props {
    pub label: [u8]^,
    pub enabled: bool = true,
    pub helper: Helper = Helper.zero(),
    pub bias: i32 = BIAS,
    pub extra: i32 = free_val() + pkg_c.bonus(),
}

pub struct Opts<T> {
    pub label: [u8]^,
    pub val: Option<T> = Option.None(),
    pub tag: Helper = Helper.four(),
}

pub const C_HELPER: Helper = Helper.four();

pub fn use_props(p: Props) -> i32 {
    if p.enabled {
        return p.helper.v + p.bias + p.extra + i32(p.label.len());
    }
    return -1;
}

pub fn use_opts_i32(o: Opts<i32>) -> i32 {
    o.val match {
        Option.Some(v) => return v + o.tag.v + i32(o.label.len()),
        Option.None => return o.tag.v + i32(o.label.len()),
    }
}
"#,
    );

    write_file(
        &root,
        "app/main.zil",
        r#"
import pkg_a;

fn free_val() -> i32 { return 999; }

fn main() -> i32 {
    // Caller locals/functions with the SAME names as defining module's `BIAS` and `free_val`
    // must NOT shadow or hijack `pkg_a.Props` field defaults, even inside a closure!
    let BIAS: i32 = 777;
    let _ = BIAS;
    let _ = free_val();

    // 1. Contextual `.{ label: "hi" }`: 0 + 10 + (3 + 5) + 2 = 20
    let a = pkg_a.use_props(.{ label: "hi" });

    // 2. Inside a closure capturing caller's `BIAS`: still uses pkg_a's BIAS=10 -> 20
    let f = () => {
        let _keep = BIAS;
        pkg_a.use_props(.{ label: "hi" })
    };
    let b = f();

    // 3. Explicit `pkg_a.Props { label: "ok" }` without importing Helper or pkg_c: 20
    let p = pkg_a.Props { label: "ok" };
    let c = pkg_a.use_props(p);

    // 4. Generic struct with Option.None() + Helper.four() defaults: 4 + 3 = 7
    let d = pkg_a.use_opts_i32(.{ label: "xyz" });
    let o = pkg_a.Opts.<i32> { label: "a" };
    // 4 + 1 = 5
    let e = pkg_a.use_opts_i32(o);

    // 5. Cross-package const calling Helper.four(): 4
    let g = pkg_a.C_HELPER.v;

    // Total: 20 + 20 + 20 + 7 + 5 + 4 = 76
    if a == 20 && b == 20 && c == 20 && d == 7 && e == 5 && g == 4 {
        return 0;
    }
    return 1;
}
"#,
    );

    build_and_run_project_o0_o2(&root.join("app"), "issue349_pos", 0);
}

#[test]
fn issue_349_cross_package_hygiene_and_visibility_negatives() {
    // Case 1: field default referencing caller local -> E-NAME-UNRESOLVED
    {
        let root = temp_dir("neg-local");
        write_package(&root, "pkg_a", "lib.zil", &[]);
        write_package(&root, "app", "main.zil", &[("pkg_a", "../pkg_a")]);
        write_file(
            &root,
            "pkg_a/lib.zil",
            "pub struct S { pub x: i32 = secret_local }\n",
        );
        write_file(
            &root,
            "app/main.zil",
            r#"
import pkg_a;
fn main() -> i32 {
    let secret_local: i32 = 9;
    let _ = secret_local;
    let s = pkg_a.S {};
    return s.x;
}
"#,
        );
        verify_project_rejected(&root.join("app"), "neg_local", "E-NAME-UNRESOLVED");
    }

    // Case 2: field default calling `with trust` fn without own `trust {}` inside caller's `trust {}`
    {
        let root = temp_dir("neg-trust");
        write_package(&root, "pkg_a", "lib.zil", &[]);
        write_package(&root, "app", "main.zil", &[("pkg_a", "../pkg_a")]);
        write_file(
            &root,
            "pkg_a/lib.zil",
            r#"
fn raw_op() -> i32 with trust { return 1; }
pub struct S { pub x: i32 = raw_op() }
"#,
        );
        write_file(
            &root,
            "app/main.zil",
            r#"
import pkg_a;
fn main() -> i32 {
    let s = trust { pkg_a.S {} };
    return s.x;
}
"#,
        );
        verify_project_rejected(&root.join("app"), "neg_trust", "E-UNSAFE-REQUIRED");
    }

    // Case 3: private field with default still rejected cross-package with E-VISIBILITY
    {
        let root = temp_dir("neg-priv");
        write_package(&root, "pkg_a", "lib.zil", &[]);
        write_package(&root, "app", "main.zil", &[("pkg_a", "../pkg_a")]);
        write_file(
            &root,
            "pkg_a/lib.zil",
            r#"
pub struct S {
    pub a: i32,
    hidden: i32 = 42,
}
"#,
        );
        write_file(
            &root,
            "app/main.zil",
            r#"
import pkg_a;
fn main() -> i32 {
    let s = pkg_a.S { a: 1 };
    return s.a;
}
"#,
        );
        verify_project_rejected(&root.join("app"), "neg_priv", "E-VISIBILITY");
    }
}

#[test]
fn issue_349_cross_package_semantic_cache_invalidates_on_default_edit() {
    let root = temp_dir("sem-cache-inv");
    let sem_cache = root.join("sem-cache");
    let exe = root.join(format!("app_bin{}", std::env::consts::EXE_SUFFIX));

    write_package(&root, "pkg_a", "lib.zil", &[]);
    write_package(&root, "app", "main.zil", &[("pkg_a", "../pkg_a")]);

    let pkg_a_v1 = r#"
pub struct Helper { pub v: i32 }
impl Helper {
    pub fn val() -> Helper { return Helper { v: 10 }; }
    pub fn val2() -> Helper { return Helper { v: 27 }; }
}
pub struct Props {
    pub label: [u8]^,
    pub helper: Helper = Helper.val(),
}
pub fn score(p: Props) -> i32 {
    return p.helper.v + i32(p.label.len());
}
"#;
    let app_src = r#"
import pkg_a;
fn main() -> i32 {
    return pkg_a.score(.{ label: "hi" });
}
"#;
    write_file(&root, "pkg_a/lib.zil", pkg_a_v1);
    write_file(&root, "app/main.zil", app_src);

    let run_build = |label: &str, expected_exit: i32| {
        let manifest = open_manifest(&root.join("app"), label);
        let mut session = CompilationSession::new();
        let opts = CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O0,
            backend: NativeBackend::Clang,
            output: Some(exe.clone()),
            semantic_cache: Some(sem_cache.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            project: Some(Arc::clone(&manifest)),
            ..CompileOptions::default()
        };
        let report = session.compile_path(&manifest.entry, &opts);
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "{label} build failed: {:?}",
            report.diagnostics
        );
        assert_eq!(report.verification_runs, 1);
        let out = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run exe");
        assert_eq!(
            out.status.code(),
            Some(expected_exit),
            "{label} unexpected exit code"
        );
    };

    // 1. Cold build: Helper.val() (10) + len("hi") (2) = 12
    run_build("cold_v1", 12);

    // 2. Warm rebuild (no edits): still 12
    run_build("warm_v1", 12);

    // 3. Edit ONLY the field default expression in pkg_a/lib.zil (`Helper.val()` -> `Helper.val2()`):
    //    must invalidate `app` under the SAME `--semantic-cache` and produce 27 + 2 = 29!
    let pkg_a_v2 = pkg_a_v1.replace("Helper.val()", "Helper.val2()");
    assert_ne!(pkg_a_v1, pkg_a_v2);
    write_file(&root, "pkg_a/lib.zil", &pkg_a_v2);
    run_build("after_default_edit_v2", 29);

    // 4. Edit ONLY a private helper called by the field default in pkg_a/lib.zil:
    //    changing `priv_v()` from 31 to 41 must also invalidate and produce 41 + 2 = 43!
    let pkg_a_v3 = r#"
fn priv_v() -> i32 { return 31; }
pub struct Helper { pub v: i32 }
pub struct Props {
    pub label: [u8]^,
    pub helper: Helper = Helper { v: priv_v() },
}
pub fn score(p: Props) -> i32 {
    return p.helper.v + i32(p.label.len());
}
"#;
    write_file(&root, "pkg_a/lib.zil", pkg_a_v3);
    run_build("priv_helper_v3", 33);

    let pkg_a_v4 = pkg_a_v3.replace("return 31;", "return 41;");
    write_file(&root, "pkg_a/lib.zil", &pkg_a_v4);
    run_build("priv_helper_v4", 43);
}
