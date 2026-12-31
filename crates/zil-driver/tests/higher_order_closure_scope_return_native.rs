//! Dual-backend native acceptance tests and soundness counterexamples for
//! Issue #322: higher-order `#Fn` closures capturing and returning `ScopePtr`s.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::{Phase, ResultCategory};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("zil-ho-closure-322-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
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

fn run_dual_native(dir: &Path, label: &str, src: &str, expected_exit: i32) {
    let entry = dir.join(format!("{label}.zil"));
    std::fs::write(&entry, src).expect("write source");

    // Verify full typeck -> solve -> independent zil-check -> LLVM IR -> structured module pipeline.
    {
        let lowered = zil_typeck::lower_source(&format!("{label}.zil"), src)
            .unwrap_or_else(|d| panic!("lower_source failed for {label}: {d:?}"));
        let cert = zil_solve::solve_module(&lowered.module, zil_solve::Budget { steps: 300_000 })
            .unwrap_or_else(|e| panic!("solve failed for {label}: {e:?}"));
        let verified = zil_check::check_module(
            lowered.module,
            &cert,
            zil_check::CheckBudget { steps: 300_000 },
        )
        .unwrap_or_else(|e| panic!("check failed for {label}: {e:?}"));
        let ir = zil_backend_llvm::emit_verified_body(&verified, true)
            .unwrap_or_else(|e| panic!("emit_verified_body failed for {label}: {e:?}"));
        zil_backend_llvm::build_structured_module(
            &ir,
            &zil_base::TargetProfile::host_llvm().triple,
            "test-fp",
        )
        .unwrap_or_else(|e| panic!("build_structured_module failed for {label}: {e:?}"));
    }

    for (cfg_label, backend, opt) in backend_configs() {
        let exe = dir.join(format!(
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
            ..CompileOptions::default()
        };
        let report = session.compile_path(&entry, &opts);
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "build failed for {label} ({cfg_label}): {:?}",
            report.diagnostics
        );
        let status = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .status()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
        assert_eq!(
            status.code(),
            Some(expected_exit),
            "unexpected exit code for {label} ({cfg_label})"
        );
    }
}

fn expect_safe_reject(dir: &Path, label: &str, src: &str, expected_needle: Option<&str>) {
    let entry = dir.join(format!("{label}.zil"));
    std::fs::write(&entry, src).expect("write source");
    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let report = session.compile_path(&entry, &opts);
    assert_eq!(
        report.status,
        ResultCategory::SafeReject,
        "expected SafeReject for {label}, got {:?}: {:?}",
        report.status,
        report.diagnostics
    );
    assert!(
        report.diagnostics.iter().all(|d| d.phase != Phase::Parse),
        "negative test {label} failed at Parse instead of semantic/verify phase: {:?}",
        report.diagnostics
    );
    let joined = report
        .diagnostics
        .iter()
        .map(|d| format!("{}: {}", d.code, d.message))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !joined.contains("UnknownBlock"),
        "negative test {label} must never leak internal UnknownBlock diagnostic, got:\n{joined}"
    );
    if let Some(needle) = expected_needle {
        assert!(
            joined.contains(needle),
            "expected diagnostic containing `{needle}` for {label}, got:\n{joined}"
        );
    }
}

#[test]
fn ho_closure_returns_captured_scope_ptr_minimal() {
    let dir = temp_dir("minimal");
    let src = r#"
struct Ui { v: i32 }
fn build<@r>(f: #Fn^() -> Ui@r) -> Ui@r { f() }
fn view<@r>(u: Ui@r) -> Ui@r { build.<@r>(() => u) }

pub fn main() -> i32 {
    r: {
        let u = Ui { v: 42 }@r;
        let out = view.<@r>(u);
        if out.*.v == 42 { return 0; }
        return 1;
    }
}
"#;
    run_dual_native(&dir, "minimal", src, 0);
}

#[test]
fn ho_closure_scope_struct_explicit_and_inferred_scope() {
    let dir = temp_dir("scope_struct");
    let src = r#"
struct @Ui { n: i64 }
fn build<@r>(f: #Fn^() -> Ui@r) -> Ui@r { f() }
fn build_named<@r, F: Fn^() -> Ui@r>(f: F) -> Ui@r { f() }

fn view_explicit<@r>(u: Ui@r) -> Ui@r { build.<@r>(() => u) }
fn view_inferred<@r>(u: Ui@r) -> Ui@r { build(() => u) }
fn view_named<@r>(u: Ui@r) -> Ui@r { build_named(() => u) }

pub fn main() -> i32 {
    let u: Ui@ = Ui { n: 12 }@;
    let a = view_explicit(u).*.n;
    let b = view_inferred(u).*.n;
    let c = view_named(u).*.n;
    if a == 12 && b == 12 && c == 12 { return 0; }
    return 1;
}
"#;
    run_dual_native(&dir, "scope_struct", src, 0);
}

#[test]
fn ho_closure_multi_region_permutation_and_nested() {
    let dir = temp_dir("multi_region_nested");
    let src = r#"
struct Ui { v: i32 }
fn build<@r>(f: #Fn^() -> Ui@r) -> Ui@r { f() }
fn mid<@r>(f: #Fn^() -> Ui@r) -> Ui@r { build.<@r>(f) }

fn pick_first<@a, @b>(a: Ui@a, b: Ui@b) -> Ui@a {
    let _ = b.*.v;
    build.<@a>(() => a)
}

fn pick_second<@a, @b>(a: Ui@a, b: Ui@b) -> Ui@b {
    let _ = a.*.v;
    build.<@b>(() => b)
}

fn pick_second_inferred<@a, @b>(a: Ui@a, b: Ui@b) -> Ui@b {
    let _ = a.*.v;
    build(() => b)
}

fn nested_second<@a, @b>(a: Ui@a, b: Ui@b) -> Ui@b {
    let _ = a.*.v;
    mid.<@b>(() => build.<@b>(() => b))
}

pub fn main() -> i32 {
    ra: {
        let a = Ui { v: 10 }@ra;
        rb: {
            let b = Ui { v: 32 }@rb;
            let p1 = pick_first.<@ra, @rb>(a, b);
            let p2 = pick_second.<@ra, @rb>(a, b);
            let p3 = pick_second_inferred(a, b);
            let p4 = nested_second.<@ra, @rb>(a, b);
            if p1.*.v + p2.*.v == 42 && p3.*.v == 32 && p4.*.v == 32 {
                return 0;
            }
            return 1;
        }
    }
}
"#;
    run_dual_native(&dir, "multi_region_nested", src, 0);
}

#[test]
fn ho_closure_direct_local_scope_and_genuine_placing_preserved() {
    let dir = temp_dir("local_and_placing");
    let src = r#"
struct Ui { v: i32 }
fn build<@r>(f: #Fn^() -> Ui@r) -> Ui@r { f() }
fn make_in<@r>(v: i32) -> Ui@r { Ui { v: v }@ }
fn make_and_observe<@r>(v: i32, f: #Fn^(Ui@r) -> i32) -> Ui@r {
    let u = Ui { v: v }@r;
    let _ = f(u);
    u
}

pub fn main() -> i32 {
    r: {
        let u = make_in.<@r>(20);
        let out = build.<@r>(() => u);
        let made = make_and_observe.<@r>(22, x => x.*.v);
        if out.*.v + made.*.v == 42 { return 0; }
        return 1;
    }
}
"#;
    run_dual_native(&dir, "local_and_placing", src, 0);
}

#[test]
fn ho_closure_rejects_wrong_region_and_escaping_local_scope() {
    let dir = temp_dir("negative");

    // 1. Inline closure returning @b when build.<@a> expects Ui@a.
    expect_safe_reject(
        &dir,
        "wrong_region_inline",
        r#"
struct Ui { v: i32 }
fn build<@r>(f: #Fn^() -> Ui@r) -> Ui@r { f() }
fn bad<@a, @b>(a: Ui@a, b: Ui@b) -> Ui@a { build.<@a>(() => b) }
pub fn main() -> i32 {
    ra: {
        let a = Ui { v: 1 }@ra;
        rb: {
            let b = Ui { v: 2 }@rb;
            let _ = bad.<@ra, @rb>(a, b);
            return 0;
        }
    }
}
"#,
        Some("E-TYPE-MISMATCH"),
    );

    // 2. Closure with explicit wrong return annotation `() -> Ui@b => b` passed to `build.<@a>`.
    expect_safe_reject(
        &dir,
        "wrong_region_explicit_annot",
        r#"
struct Ui { v: i32 }
fn build<@r>(f: #Fn^() -> Ui@r) -> Ui@r { f() }
fn bad<@a, @b>(a: Ui@a, b: Ui@b) -> Ui@a { build.<@a>(() -> Ui@b => b) }
pub fn main() -> i32 {
    ra: {
        let a = Ui { v: 1 }@ra;
        rb: {
            let b = Ui { v: 2 }@rb;
            let _ = bad.<@ra, @rb>(a, b);
            return 0;
        }
    }
}
"#,
        Some("E-TYPE-MISMATCH"),
    );

    // 3. Pre-bound closure returning @b passed to `build.<@a>(f)`.
    expect_safe_reject(
        &dir,
        "wrong_region_prebound",
        r#"
struct Ui { v: i32 }
fn build<@r>(f: #Fn^() -> Ui@r) -> Ui@r { f() }
fn bad<@a, @b>(a: Ui@a, b: Ui@b) -> Ui@a {
    let f = () => b;
    build.<@a>(f)
}
pub fn main() -> i32 {
    ra: {
        let a = Ui { v: 1 }@ra;
        rb: {
            let b = Ui { v: 2 }@rb;
            let _ = bad.<@ra, @rb>(a, b);
            return 0;
        }
    }
}
"#,
        Some("E-TYPE-MISMATCH"),
    );

    // 4. Inner lexical scope pointer escaping into outer generic scope @r via higher-order closure.
    expect_safe_reject(
        &dir,
        "inner_local_escape_generic",
        r#"
struct Ui { v: i32 }
fn build<@r>(f: #Fn^() -> Ui@r) -> Ui@r { f() }
fn bad<@r>(u: Ui@r) -> Ui@r {
    s: {
        let local = Ui { v: 99 }@s;
        return build.<@r>(() => local);
    }
}
pub fn main() -> i32 {
    r: {
        let u = Ui { v: 1 }@r;
        let out = bad.<@r>(u);
        if out.*.v == 99 { return 0; }
        return 1;
    }
}
"#,
        None,
    );

    // 5. Inner lexical scope pointer escaping outer lexical scope via `build.<@r>(() => local)` in main.
    expect_safe_reject(
        &dir,
        "inner_local_escape_main",
        r#"
struct Ui { v: i32 }
fn build<@r>(f: #Fn^() -> Ui@r) -> Ui@r { f() }
pub fn main() -> i32 {
    r: {
        let out = s: {
            let local = Ui { v: 99 }@s;
            build.<@r>(() => local)
        };
        if out.*.v == 99 { return 0; }
        return 1;
    }
}
"#,
        Some("EscapingLocalBorrow"),
    );

    // 6. Calling a genuine placing function from a caller without placement permission
    // must report a clear E-TYPE-ARGUMENT diagnostic, NEVER silent empty blocks / UnknownBlock.
    expect_safe_reject(
        &dir,
        "missing_placing_permission_clear_diag",
        r#"
struct Ui { v: i32 }
fn make_in<@r>() -> Ui@r { Ui { v: 1 }@r }
fn bad<@r>(u: Ui@r) -> Ui@r { make_in.<@r>() }
pub fn main() -> i32 {
    r: {
        let u = Ui { v: 1 }@r;
        let _ = bad.<@r>(u);
        return 0;
    }
}
"#,
        Some("E-TYPE-ARGUMENT"),
    );
}

#[test]
fn ho_closure_nested_in_generic_config_record_preserves_scope_regions() {
    let dir = temp_dir("nested_cfg_record");
    let src = r#"
struct Ui { v: i32 }

struct Cfg<F> {
    make: F,
}

fn run_cfg<@r, F>(cfg: Cfg<F>) -> Ui@r where F: Fn^() -> Ui@r {
    cfg.make()
}

fn run_with_cfg<@r, F>(u: Ui@r, cfg: Cfg<F>) -> Ui@r where F: Fn^(Ui@r) -> Ui@r {
    cfg.make(u)
}

fn pick_second_cfg<@a, @b>(a: Ui@a, b: Ui@b) -> Ui@b {
    let _ = a.*.v;
    run_cfg.<@b>(.{ make: () => b })
}

fn use_cfg_inferred_from_arg<@r>(u: Ui@r) -> Ui@r {
    run_with_cfg(u, .{ make: (x) => x })
}

fn use_named_cfg<@r>(u: Ui@r) -> Ui@r {
    run_cfg.<@r>(Cfg { make: () => u })
}

pub fn main() -> i32 {
    ra: {
        let a = Ui { v: 10 }@ra;
        rb: {
            let b = Ui { v: 25 }@rb;
            let p1 = pick_second_cfg.<@ra, @rb>(a, b);
            let p2 = use_cfg_inferred_from_arg.<@ra>(a);
            let p3 = use_named_cfg.<@rb>(b);
            if p1.*.v + p2.*.v + p3.*.v == 60 { return 0; }
            return 1;
        }
    }
}
"#;
    run_dual_native(&dir, "nested_cfg_record_ok", src, 0);

    expect_safe_reject(
        &dir,
        "nested_cfg_record_wrong_region",
        r#"
struct Ui { v: i32 }
struct Cfg<F> { make: F }
fn run_cfg<@r, F>(cfg: Cfg<F>) -> Ui@r where F: Fn^() -> Ui@r {
    cfg.make()
}
fn bad<@a, @b>(a: Ui@a, b: Ui@b) -> Ui@a {
    let _ = a.*.v;
    run_cfg.<@a>(.{ make: () => b })
}
pub fn main() -> i32 {
    ra: {
        let a = Ui { v: 1 }@ra;
        rb: {
            let b = Ui { v: 2 }@rb;
            let _ = bad.<@ra, @rb>(a, b);
            return 0;
        }
    }
}
"#,
        Some("E-TYPE-MISMATCH"),
    );
}
