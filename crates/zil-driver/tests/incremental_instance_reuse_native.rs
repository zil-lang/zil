//! Integration tests for incremental instance reuse, demand-driven THIR
//! recovery, preserved monomorphization interning tables, and fail-closed
//! recovery vs genuine user diagnostics.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use zil_base::{Phase, ResultCategory};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, CompileReport, NativeBackend, Optimization,
    Stage, compile_path,
};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "zil-inc-reuse-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn copy_dir_all(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create dst dir");
    for entry in fs::read_dir(src).expect("read src dir") {
        let entry = entry.expect("dir entry");
        let ty = entry.file_type().expect("file type");
        let dst_path = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_all(&entry.path(), &dst_path);
        } else {
            fs::copy(entry.path(), dst_path).expect("copy file");
        }
    }
}

fn native_backend() -> NativeBackend {
    #[cfg(feature = "llvm-api")]
    {
        NativeBackend::LlvmApi
    }
    #[cfg(not(feature = "llvm-api"))]
    {
        NativeBackend::Clang
    }
}

fn build_opts(exe: &Path, sem_cache: Option<&Path>, obj_cache: Option<&Path>) -> CompileOptions {
    CompileOptions {
        stop_after: Stage::Build,
        optimization: Optimization::O0,
        backend: native_backend(),
        output: Some(exe.to_path_buf()),
        codegen: CodegenOptions { units: 2, jobs: 2 },
        semantic_cache: sem_cache.map(Path::to_path_buf),
        object_cache: obj_cache.map(Path::to_path_buf),
        ..Default::default()
    }
}

fn run_bin(exe: &Path) -> (i32, String) {
    let out = Command::new(exe)
        .output()
        .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
    let code = out.status.code().expect("process exit code");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    (code, stdout)
}

fn normalize_timing_stdout(s: &str) -> String {
    s.split_whitespace()
        .map(|tok| {
            if let Some((k, _)) = tok.split_once('=')
                && k.ends_with("_us")
            {
                format!("{k}=<timing>")
            } else {
                tok.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn assert_build_matches_fresh(
    label: &str,
    entry: &Path,
    warm_report: &CompileReport,
    warm_exe: &Path,
    fresh_exe: &Path,
) {
    let fresh_opts = build_opts(fresh_exe, None, None);
    let fresh_report = compile_path(entry, &fresh_opts);
    assert_eq!(
        warm_report.status, fresh_report.status,
        "{label}: warm status {:?} != fresh status {:?} (warm diags={:?}, fresh diags={:?})",
        warm_report.status, fresh_report.status, warm_report.diagnostics, fresh_report.diagnostics
    );
    assert_eq!(
        warm_report.phase, fresh_report.phase,
        "{label}: warm phase {:?} != fresh phase {:?}",
        warm_report.phase, fresh_report.phase
    );
    if fresh_report.status == ResultCategory::Success {
        let (warm_code, warm_out) = run_bin(warm_exe);
        let (fresh_code, fresh_out) = run_bin(fresh_exe);
        assert_eq!(
            (warm_code, normalize_timing_stdout(&warm_out)),
            (fresh_code, normalize_timing_stdout(&fresh_out)),
            "{label}: native execution mismatch between incremental and fresh build"
        );
    } else {
        let warm_diags: Vec<_> = warm_report
            .diagnostics
            .iter()
            .map(|d| (&d.code, d.span))
            .collect();
        let fresh_diags: Vec<_> = fresh_report
            .diagnostics
            .iter()
            .map(|d| (&d.code, d.span))
            .collect();
        assert_eq!(
            warm_diags, fresh_diags,
            "{label}: diagnostic codes/spans mismatch between incremental and fresh build"
        );
    }
}

/// Real `zui-integrated` single-point edit must reuse unchanged roots across
/// both resident and on-disk caches with zero full fallback, zero missing maps,
/// demand-driven THIR recovery, and exact native parity with a cold build.
#[test]
fn zui_integrated_single_edit_reuses_roots_without_full_fallback_and_matches_cold() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let dir = temp_dir("zui-edit");
    let dst_mainline = dir.join("examples").join("mainline");
    copy_dir_all(&repo_root.join("examples").join("mainline"), &dst_mainline);
    let entry = dst_mainline.join("zui-integrated").join("main.zil");
    let sem_cache = dir.join("sem-cache");
    let obj_cache = dir.join("obj-cache");
    let warm_exe = dir.join(format!("zui_warm{}", std::env::consts::EXE_SUFFIX));
    let fresh_exe = dir.join(format!("zui_fresh{}", std::env::consts::EXE_SUFFIX));

    let check_opts = CompileOptions {
        stop_after: Stage::Verify,
        semantic_cache: Some(sem_cache.clone()),
        ..Default::default()
    };

    // 1. Cold check + resident baseline.
    let mut session = CompilationSession::new();
    let cold = session.compile_path(&entry, &check_opts);
    assert_eq!(
        cold.status,
        ResultCategory::Success,
        "cold zui check failed: {:?}",
        cold.diagnostics
    );
    assert_eq!(cold.reused_typeck_fns, 0);
    assert_eq!(cold.full_fallback_rebuilds, 0);
    let cold_instances = cold.incremental_reuse.rebuilt_instances;
    assert!(cold_instances > 500, "expected full ZUI instance count");

    // 2. Apply single-point edit in `zui-integrated/main.zil`.
    let orig = fs::read_to_string(&entry).expect("read zui main");
    let edited = orig.replacen(
        "if r.matches_unfiltered != 111 { return 21; }",
        "if r.matches_unfiltered != 111 { return 51; }",
        1,
    );
    assert_ne!(orig, edited, "expected unique ZUI edit anchor");
    fs::write(&entry, &edited).expect("write edited zui main");

    // 3. Resident edit: zero fallback, high root reuse, exact instance accounting.
    let res_edit = session.compile_path(&entry, &check_opts);
    assert_eq!(res_edit.status, ResultCategory::Success);
    assert_eq!(res_edit.full_fallback_rebuilds, 0);
    assert_eq!(res_edit.candidate_rejections, 0);
    assert!(res_edit.fallback_reason.is_none());
    assert!(
        res_edit.reused_typeck_fns >= 400,
        "expected >= 400 reused roots on ZUI edit, got {}/{}",
        res_edit.reused_typeck_fns,
        res_edit.total_typeck_fns
    );
    assert_eq!(
        res_edit.incremental_reuse.committed_roots,
        res_edit.reused_typeck_fns
    );
    assert_eq!(
        res_edit.incremental_reuse.remapped_instances,
        res_edit.reused_typeck_fns
    );
    assert!(
        res_edit.incremental_reuse.reinferred_roots > 0,
        "expected demand-driven THIR re-inference on dynamic/scoped ZUI instances"
    );
    assert_eq!(res_edit.incremental_reuse.missing_maps, 0);
    assert_eq!(
        res_edit.incremental_reuse.remapped_instances
            + res_edit.incremental_reuse.rebuilt_instances,
        cold_instances,
        "remapped + rebuilt instance count must match cold build"
    );

    // 4. Fresh session using disk `--semantic-cache` + native build parity vs cold build.
    fs::write(&entry, &orig).expect("restore orig");
    let mut disk_cold_s = CompilationSession::new();
    let _ = disk_cold_s.compile_path(
        &entry,
        &build_opts(&warm_exe, Some(&sem_cache), Some(&obj_cache)),
    );
    fs::write(&entry, &edited).expect("re-apply edit");
    let mut disk_edit_s = CompilationSession::new();
    let disk_edit = disk_edit_s.compile_path(
        &entry,
        &build_opts(&warm_exe, Some(&sem_cache), Some(&obj_cache)),
    );
    assert_eq!(disk_edit.status, ResultCategory::Success);
    assert_eq!(disk_edit.full_fallback_rebuilds, 0);
    assert!(disk_edit.reused_typeck_fns >= 400);
    assert_eq!(disk_edit.incremental_reuse.missing_maps, 0);
    assert_build_matches_fresh("zui-disk-edit", &entry, &disk_edit, &warm_exe, &fresh_exe);
    let _ = fs::remove_dir_all(&dir);
}

/// Covers the full mutation matrix against a warm cache:
/// - generic type argument change
/// - adding and removing a trait impl
/// - closure capture change
/// - `select` arm result type change
/// - private helper domain/borrow origin change
///
/// Every state is compared against a brand-new no-cache build (status, diagnostic
/// spans, and native exit code).
#[test]
fn warm_cache_mutations_generic_impl_closure_select_and_domain_origin_match_fresh() {
    let dir = temp_dir("mutation-matrix");
    let sem_cache = dir.join("sem-cache");
    let obj_cache = dir.join("obj-cache");
    let warm_exe = dir.join(format!("warm{}", std::env::consts::EXE_SUFFIX));
    let fresh_exe = dir.join(format!("fresh{}", std::env::consts::EXE_SUFFIX));

    // Clean leaf utility module (must remain reused across edits to `main.zil`).
    fs::write(
        dir.join("leaf.zil"),
        r#"
pub fn add_const(x: i64) -> i64 { return x + 7; }
pub fn mul_const(x: i64) -> i64 { return x * 3; }
pub fn id_val<T>(v: T) -> T { return v; }

pub trait Meter {
    fn measure(self^) -> i64 with sync;
}

pub struct Gauge { pub v: i64 }

impl Meter for Gauge {
    fn measure(self^) -> i64 with sync { return self.v + 1; }
}
"#,
    )
    .expect("write leaf.zil");

    // Domain helper module whose private helper changes domain read/borrow behavior in mutation 5:
    // v1 reads `@a` before `yield_now()` (safe in `serial @d1`);
    // v2 switches the private helper to read `@b` before `yield_now()` (still safe, +8 runtime delta);
    // v3 holds a `@a` borrow across `yield_now()` with identical syntax signature and `may_suspend == true`,
    // forcing downstream `main` (`serial @d1`) to invalidate and SafeReject identically to fresh!
    let domain_v1 = r#"
pub struct Bank { pub a: i64, pub b: i64 }

fn pick_priv<@a, @b>(x: Bank@a, y: Bank@b) -> i64 with @a^, @b^ {
    let v = x.a;
    let _ = y.b;
    yield_now();
    return v;
}

pub fn pick_pub<@a, @b>(x: Bank@a, y: Bank@b) -> i64 with @a^, @b^ {
    return pick_priv(x, y);
}
"#;
    let domain_v2 = r#"
pub struct Bank { pub a: i64, pub b: i64 }

fn pick_priv<@a, @b>(x: Bank@a, y: Bank@b) -> i64 with @a^, @b^ {
    let v = y.a;
    let _ = x.b;
    yield_now();
    return v;
}

pub fn pick_pub<@a, @b>(x: Bank@a, y: Bank@b) -> i64 with @a^, @b^ {
    return pick_priv(x, y);
}
"#;
    let domain_v3_cross_suspend_borrow = r#"
pub struct Bank { pub a: i64, pub b: i64 }

fn pick_priv<@a, @b>(x: Bank@a, y: Bank@b) -> i64 with @a^, @b^ {
    let r = x.a^;
    let _ = y.b;
    yield_now();
    return r.*;
}

pub fn pick_pub<@a, @b>(x: Bank@a, y: Bank@b) -> i64 with @a^, @b^ {
    return pick_priv(x, y);
}
"#;
    fs::write(dir.join("domain_mod.zil"), domain_v1).expect("write domain_mod.zil");

    let main_path = dir.join("main.zil");
    let write_main = |body: &str| {
        fs::write(&main_path, body).expect("write main.zil");
    };

    // Baseline v1: generic i64, Gauge impl, closure capturing 1 value, select -> i64, serial domain pick_pub.
    write_main(
        r#"
import leaf;
import domain_mod;

struct Alt { v: i64 }

fn slow_a(x: i64) -> i64 {
    yield_now();
    yield_now();
    return x + 10;
}

fn fast_b(x: i64) -> i64 {
    yield_now();
    return x + 2;
}

fn eval_domains() -> i64 {
    var out: i64 = 0;
    d1: {
        let b1 = domain_mod.Bank { a: 1, b: 2 }@d1;
        d2: {
            let b2 = domain_mod.Bank { a: 9, b: 10 }@d2;
            serial @d1 {
                out = domain_mod.pick_pub(b1, b2);
            }
        }
    }
    return out;
}

fn main() -> i32 {
    let g = leaf.Gauge { v: 4 };
    let dm: dyn leaf.Meter^ = g^;
    let gen_v = leaf.id_val.<i64>(10);
    let base: i64 = 3;
    let cl = (x: i64) => x + base;
    let t = go {
        return select {
            a = slow_a(1) => a,
            b = fast_b(5) => b,
        };
    };
    let sel = t.wait();
    let chosen = eval_domains();
    let total = leaf.add_const(dm.measure()) + leaf.mul_const(gen_v) + cl(2) + sel + chosen;
    return i32(total);
}
"#,
    );

    let mut session = CompilationSession::new();
    let w_opts = build_opts(&warm_exe, Some(&sem_cache), Some(&obj_cache));

    let r0 = session.compile_path(&main_path, &w_opts);
    assert_eq!(r0.status, ResultCategory::Success, "{:?}", r0.diagnostics);
    assert_build_matches_fresh("v0-baseline", &main_path, &r0, &warm_exe, &fresh_exe);

    // Mutation 1: change generic type argument (i64 -> i32) while keeping leaf clean.
    write_main(
        r#"
import leaf;
import domain_mod;

struct Alt { v: i64 }

fn slow_a(x: i64) -> i64 {
    yield_now();
    yield_now();
    return x + 10;
}

fn fast_b(x: i64) -> i64 {
    yield_now();
    return x + 2;
}

fn eval_domains() -> i64 {
    var out: i64 = 0;
    d1: {
        let b1 = domain_mod.Bank { a: 1, b: 2 }@d1;
        d2: {
            let b2 = domain_mod.Bank { a: 9, b: 10 }@d2;
            serial @d1 {
                out = domain_mod.pick_pub(b1, b2);
            }
        }
    }
    return out;
}

fn main() -> i32 {
    let g = leaf.Gauge { v: 4 };
    let dm: dyn leaf.Meter^ = g^;
    let gen_v = i64(leaf.id_val.<i32>(12i32));
    let base: i64 = 3;
    let cl = (x: i64) => x + base;
    let t = go {
        return select {
            a = slow_a(1) => a,
            b = fast_b(5) => b,
        };
    };
    let sel = t.wait();
    let chosen = eval_domains();
    let total = leaf.add_const(dm.measure()) + leaf.mul_const(gen_v) + cl(2) + sel + chosen;
    return i32(total);
}
"#,
    );
    let r1 = session.compile_path(&main_path, &w_opts);
    assert_eq!(r1.status, ResultCategory::Success, "{:?}", r1.diagnostics);
    assert_eq!(r1.full_fallback_rebuilds, 0);
    assert!(r1.reused_typeck_fns >= 2, "expected leaf roots reused");
    assert_build_matches_fresh("m1-generic-arg", &main_path, &r1, &warm_exe, &fresh_exe);

    // Mutation 2a: add a new trait impl `impl leaf.Meter for Alt` and dispatch via dyn.
    write_main(
        r#"
import leaf;
import domain_mod;

struct Alt { v: i64 }

impl leaf.Meter for Alt {
    fn measure(self^) -> i64 with sync { return self.v * 2; }
}

fn slow_a(x: i64) -> i64 {
    yield_now();
    yield_now();
    return x + 10;
}

fn fast_b(x: i64) -> i64 {
    yield_now();
    return x + 2;
}

fn eval_domains() -> i64 {
    var out: i64 = 0;
    d1: {
        let b1 = domain_mod.Bank { a: 1, b: 2 }@d1;
        d2: {
            let b2 = domain_mod.Bank { a: 9, b: 10 }@d2;
            serial @d1 {
                out = domain_mod.pick_pub(b1, b2);
            }
        }
    }
    return out;
}

fn main() -> i32 {
    let a = Alt { v: 6 };
    let dm: dyn leaf.Meter^ = a^;
    let gen_v = i64(leaf.id_val.<i32>(12i32));
    let base: i64 = 3;
    let cl = (x: i64) => x + base;
    let t = go {
        return select {
            a = slow_a(1) => a,
            b = fast_b(5) => b,
        };
    };
    let sel = t.wait();
    let chosen = eval_domains();
    let total = leaf.add_const(dm.measure()) + leaf.mul_const(gen_v) + cl(2) + sel + chosen;
    return i32(total);
}
"#,
    );
    let r2a = session.compile_path(&main_path, &w_opts);
    assert_eq!(r2a.status, ResultCategory::Success, "{:?}", r2a.diagnostics);
    assert_eq!(r2a.full_fallback_rebuilds, 0);
    assert_build_matches_fresh("m2a-add-impl", &main_path, &r2a, &warm_exe, &fresh_exe);

    // Mutation 2b: remove the trait impl while still attempting `dyn leaf.Meter^` coercion (must reject identically to fresh!).
    write_main(
        r#"
import leaf;
import domain_mod;

struct Alt { v: i64 }

fn main() -> i32 {
    let a = Alt { v: 6 };
    let dm: dyn leaf.Meter^ = a^;
    return i32(dm.measure());
}
"#,
    );
    let r2b = session.compile_path(&main_path, &w_opts);
    assert_eq!(r2b.status, ResultCategory::SafeReject);
    assert_eq!(r2b.phase, Phase::Types);
    assert_eq!(
        r2b.full_fallback_rebuilds, 0,
        "genuine user type error after removing impl must not purge valid baseline"
    );
    assert_build_matches_fresh(
        "m2b-remove-impl-err",
        &main_path,
        &r2b,
        &warm_exe,
        &fresh_exe,
    );

    // Mutation 3 & 4: change closure captures (multiple captured locals) AND change `select` arm result type (i64 -> (i64, i64)).
    write_main(
        r#"
import leaf;
import domain_mod;

fn slow_pair(x: i64) -> (i64, i64) {
    yield_now();
    yield_now();
    return (x + 10, x + 20);
}

fn fast_pair(x: i64) -> (i64, i64) {
    yield_now();
    return (x + 2, x + 4);
}

fn eval_domains() -> i64 {
    var out: i64 = 0;
    d1: {
        let b1 = domain_mod.Bank { a: 1, b: 2 }@d1;
        d2: {
            let b2 = domain_mod.Bank { a: 9, b: 10 }@d2;
            serial @d1 {
                out = domain_mod.pick_pub(b1, b2);
            }
        }
    }
    return out;
}

fn main() -> i32 {
    let g = leaf.Gauge { v: 4 };
    let dm: dyn leaf.Meter^ = g^;
    let base1: i64 = 3;
    let base2: i64 = 5;
    let cl = (x: i64) => x + base1 + base2;
    let t = go {
        let p = select {
            a = slow_pair(1) => a,
            b = fast_pair(5) => b,
        };
        return p.0 + p.1;
    };
    let sel = t.wait();
    let chosen = eval_domains();
    let total = leaf.add_const(dm.measure()) + cl(2) + sel + chosen;
    return i32(total);
}
"#,
    );
    let r34 = session.compile_path(&main_path, &w_opts);
    assert_eq!(r34.status, ResultCategory::Success, "{:?}", r34.diagnostics);
    assert_eq!(r34.full_fallback_rebuilds, 0);
    assert!(
        r34.reused_typeck_fns >= 2,
        "baseline preserved across r2b user error must immediately reuse leaf roots"
    );
    assert_build_matches_fresh(
        "m34-closure-and-select-type",
        &main_path,
        &r34,
        &warm_exe,
        &fresh_exe,
    );

    // Mutation 5a: edit private helper in `domain_mod.zil` so the active domain read switches from `@a` (`b1.a = 1`) to `@b` (`b2.a = 9`).
    fs::write(dir.join("domain_mod.zil"), domain_v2).expect("write domain_v2");
    let r5a = session.compile_path(&main_path, &w_opts);
    assert_eq!(r5a.status, ResultCategory::Success, "{:?}", r5a.diagnostics);
    assert_eq!(r5a.full_fallback_rebuilds, 0);
    assert!(
        r5a.reused_typeck_fns >= 2,
        "unrelated leaf module must stay reused during domain_mod edit"
    );
    assert_build_matches_fresh(
        "m5a-private-helper-domain-read-switch",
        &main_path,
        &r5a,
        &warm_exe,
        &fresh_exe,
    );
    let (v1_code, _) = {
        fs::write(dir.join("domain_mod.zil"), domain_v1).expect("restore v1");
        let tmp_exe = dir.join(format!("v1_check{}", std::env::consts::EXE_SUFFIX));
        let rep = compile_path(&main_path, &build_opts(&tmp_exe, None, None));
        assert_eq!(rep.status, ResultCategory::Success);
        run_bin(&tmp_exe)
    };
    let (v2_code, _) = run_bin(&warm_exe);
    assert_eq!(
        v2_code - v1_code,
        8,
        "switching private helper domain read from b1.a (1) to b2.a (9) must change runtime exit code by +8"
    );

    // Mutation 5b: private helper now holds a `@a` borrow across `yield_now()` with identical
    // public signature and `may_suspend == true`; `main.zil`'s `serial @d1` caller MUST
    // invalidate and SafeReject identically to a fresh no-cache build!
    fs::write(dir.join("domain_mod.zil"), domain_v3_cross_suspend_borrow).expect("write domain_v3");
    let r5b = session.compile_path(&main_path, &w_opts);
    assert_eq!(
        r5b.status,
        ResultCategory::SafeReject,
        "holding @a borrow across yield_now() inside serial @d1 must SafeReject"
    );
    assert_eq!(
        r5b.full_fallback_rebuilds, 0,
        "genuine safety rejection after private helper domain-borrow edit must not purge valid baseline"
    );
    assert_build_matches_fresh(
        "m5b-private-helper-cross-suspend-domain-borrow",
        &main_path,
        &r5b,
        &warm_exe,
        &fresh_exe,
    );

    let _ = fs::remove_dir_all(&dir);
}

/// Strictly distinguishes hand-corrupted cache candidates (missing source map,
/// bad certificate in `.zsem`, and bad prebuilt certificate inside `.zbase`)
/// from genuine user diagnostic -> fix -> restore workflows.
#[test]
fn corrupted_candidates_recover_fail_closed_while_user_errors_preserve_baseline() {
    let dir = temp_dir("corrupt-vs-user-err");
    let sem_cache = dir.join("sem-cache");
    let obj_cache = dir.join("obj-cache");
    let warm_exe = dir.join(format!("warm{}", std::env::consts::EXE_SUFFIX));
    let fresh_exe = dir.join(format!("fresh{}", std::env::consts::EXE_SUFFIX));

    fs::write(
        dir.join("util.zil"),
        r#"
pub fn helper_a(x: i64) -> i64 {
    var acc: i64 = 10;
    if x > 0 {
        acc = acc + x;
    } else {
        acc = acc + 20;
    }
    return acc;
}
pub fn helper_b(x: i64) -> i64 { return x * 2; }
"#,
    )
    .expect("write util.zil");

    let main_path = dir.join("main.zil");
    let main_v1 = r#"
import util;
fn main() -> i32 {
    return i32(util.helper_a(5) + util.helper_b(4));
}
"#;
    let main_err = r#"
import util;
fn main() -> i32 {
    let bad: i64 = true;
    return i32(util.helper_a(bad) + util.helper_b(4));
}
"#;
    let main_v2 = r#"
import util;
fn main() -> i32 {
    return i32(util.helper_a(7) + util.helper_b(4));
}
"#;
    fs::write(&main_path, main_v1).expect("write main v1");

    let check_opts = CompileOptions {
        stop_after: Stage::Verify,
        semantic_cache: Some(sem_cache.clone()),
        ..Default::default()
    };

    // Warm disk cache.
    let mut s0 = CompilationSession::new();
    let r0 = s0.compile_path(&main_path, &check_opts);
    assert_eq!(r0.status, ResultCategory::Success);

    // Case 1: Hand-corrupt `.zsem` by removing a FunctionSourceMap (missing map).
    let zsem_path = fs::read_dir(&sem_cache)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "zsem"))
        .expect("expected .zsem file");
    {
        let raw = fs::read(&zsem_path).unwrap();
        let (module, mut smap, cert) =
            zil_ir::body::decode_semantic_candidate(&raw).expect("decode zsem");
        smap.functions.pop();
        let forged = zil_ir::body::encode_semantic_candidate(&module, &smap, &cert);
        fs::write(&zsem_path, forged).unwrap();
    }
    let mut s_miss_map = CompilationSession::new();
    let r_miss_map = s_miss_map.compile_path(&main_path, &check_opts);
    assert_eq!(r_miss_map.status, ResultCategory::Success);
    assert_eq!(r_miss_map.candidate_rejections, 1);
    assert_eq!(r_miss_map.full_fallback_rebuilds, 1);
    assert_eq!(
        r_miss_map.fallback_reason.as_deref(),
        Some("cached_candidate_fidelity_rejected")
    );
    assert_eq!(r_miss_map.verification_runs, 1);

    // Case 2: Hand-corrupt `.zsem` certificate (bad cert with valid envelope).
    {
        let raw = fs::read(&zsem_path).unwrap();
        let (module, smap, mut cert) =
            zil_ir::body::decode_semantic_candidate(&raw).expect("decode zsem");
        cert.functions.clear();
        let forged = zil_ir::body::encode_semantic_candidate(&module, &smap, &cert);
        fs::write(&zsem_path, forged).unwrap();
    }
    let mut s_bad_cert = CompilationSession::new();
    let r_bad_cert = s_bad_cert.compile_path(&main_path, &check_opts);
    assert_eq!(r_bad_cert.status, ResultCategory::Success);
    assert_eq!(r_bad_cert.candidate_rejections, 1);
    assert_eq!(r_bad_cert.full_fallback_rebuilds, 1);
    assert_eq!(
        r_bad_cert.fallback_reason.as_deref(),
        Some("cached_candidate_check_rejected")
    );
    assert_eq!(r_bad_cert.verification_attempts, 2);
    assert_eq!(r_bad_cert.verification_runs, 1);

    // Case 3: Hand-corrupt `.zbase` incremental baseline with a valid SHA-256 envelope
    // whose embedded certificate clears every function's invariants (simulating a bad
    // prebuilt incremental certificate during an edit).
    let zbase_path = fs::read_dir(&sem_cache)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "zbase"))
        .expect("expected .zbase file");
    {
        let raw = fs::read(&zbase_path).unwrap();
        assert!(raw.len() > 44 && &raw[0..4] == b"ZBAS");
        let payload = &raw[44..];
        // Locate embedded `zsem` slice at the end of `ZBAS` payload by walking dep_records.
        let mut pos = 0usize;
        let count = u32::from_le_bytes(payload[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 4;
        for _ in 0..count {
            let plen = u32::from_le_bytes(payload[pos..pos + 4].try_into().unwrap()) as usize;
            pos += 4 + plen + 4 + 32 + 32 + 32 + 1;
        }
        let zsem_len = u32::from_le_bytes(payload[pos..pos + 4].try_into().unwrap()) as usize;
        let zsem_slice = &payload[pos + 4..pos + 4 + zsem_len];
        let (module, smap, mut cert) =
            zil_ir::body::decode_semantic_candidate(zsem_slice).expect("decode embedded zsem");
        for fc in &mut cert.functions {
            fc.invariants.clear();
        }
        let forged_zsem = zil_ir::body::encode_semantic_candidate(&module, &smap, &cert);
        let mut new_payload = payload[..pos].to_vec();
        new_payload.extend_from_slice(&(forged_zsem.len() as u32).to_le_bytes());
        new_payload.extend_from_slice(&forged_zsem);
        let new_fp = zil_base::Fingerprint::of(&new_payload);
        let mut forged_zbase = Vec::with_capacity(44 + new_payload.len());
        forged_zbase.extend_from_slice(&raw[0..12]);
        forged_zbase.extend_from_slice(&new_fp.0);
        forged_zbase.extend_from_slice(&new_payload);
        fs::write(&zbase_path, forged_zbase).unwrap();
    }
    fs::write(&main_path, main_v2).expect("edit main for bad zbase cert test");
    let mut s_bad_zbase = CompilationSession::new();
    let r_bad_zbase = s_bad_zbase.compile_path(&main_path, &check_opts);
    assert_eq!(r_bad_zbase.status, ResultCategory::Success);
    assert_eq!(
        r_bad_zbase.candidate_rejections, 1,
        "forged .zbase prebuilt cert must be rejected by zil-check"
    );
    assert_eq!(r_bad_zbase.full_fallback_rebuilds, 1);
    assert_eq!(
        r_bad_zbase.fallback_reason.as_deref(),
        Some("checker_rejected_incremental")
    );
    assert_eq!(r_bad_zbase.verification_attempts, 2);
    assert_eq!(r_bad_zbase.verification_runs, 1);

    let json_bad = r_bad_zbase.to_json();
    assert!(
        json_bad.contains("\"fallback_reason\":\"checker_rejected_incremental\"")
            && json_bad.contains("\"incremental_reuse\":{"),
        "CompileReport::to_json() must expose fallback_reason and incremental_reuse: {json_bad}"
    );

    // Case 4: Genuine user diagnostic -> fix -> restore in a resident session.
    // Must match fresh diagnostic spans, preserve the valid baseline on error,
    // reuse `util` roots immediately on fix, and hit exact cache on restore.
    fs::write(&main_path, main_v1).expect("reset main_v1");
    let mut s_edit = CompilationSession::new();
    let w_opts = build_opts(&warm_exe, Some(&sem_cache), Some(&obj_cache));
    let r_warm = s_edit.compile_path(&main_path, &w_opts);
    assert_eq!(r_warm.status, ResultCategory::Success);

    fs::write(&main_path, main_err).expect("write main_err");
    let r_err = s_edit.compile_path(&main_path, &w_opts);
    assert_eq!(r_err.status, ResultCategory::SafeReject);
    assert_eq!(r_err.phase, Phase::Types);
    assert_eq!(
        r_err.candidate_rejections, 0,
        "genuine user type error must not be misclassified as candidate rejection"
    );
    assert_eq!(
        r_err.full_fallback_rebuilds, 0,
        "genuine user type error must not count as full fallback rebuild"
    );
    assert!(r_err.fallback_reason.is_none());
    assert_build_matches_fresh("user-err", &main_path, &r_err, &warm_exe, &fresh_exe);

    fs::write(&main_path, main_v2).expect("write main_v2");
    let r_fix = s_edit.compile_path(&main_path, &w_opts);
    assert_eq!(r_fix.status, ResultCategory::Success);
    assert_eq!(r_fix.full_fallback_rebuilds, 0);
    assert!(
        r_fix.reused_typeck_fns >= 2,
        "fixing genuine user error must immediately reuse preserved baseline roots: reused={}",
        r_fix.reused_typeck_fns
    );
    let json_fix = r_fix.to_json();
    assert!(
        json_fix.contains("\"fallback_reason\":null")
            && json_fix.contains(&format!(
                "\"committed_roots\":{}",
                r_fix.incremental_reuse.committed_roots
            )),
        "clean incremental CompileReport::to_json() must expose committed_roots and null fallback_reason: {json_fix}"
    );
    assert_build_matches_fresh("user-fix", &main_path, &r_fix, &warm_exe, &fresh_exe);

    // Case 5: Genuine user Phase::Analyze (solver borrow-conflict) safety error
    // must also preserve the baseline so fixing it reuses `util` immediately.
    let main_borrow_err = r#"
import util;
fn main() -> i32 {
    var x: i64 = 5;
    let r1 = x~;
    let r2 = x~;
    r1.* = 1;
    r2.* = 2;
    return i32(util.helper_a(x));
}
"#;
    fs::write(&main_path, main_borrow_err).expect("write main_borrow_err");
    let r_borrow = s_edit.compile_path(&main_path, &w_opts);
    assert_eq!(r_borrow.status, ResultCategory::SafeReject);
    assert_eq!(r_borrow.phase, Phase::Analyze);
    assert_eq!(r_borrow.candidate_rejections, 0);
    assert_eq!(r_borrow.full_fallback_rebuilds, 0);
    assert!(r_borrow.fallback_reason.is_none());
    assert_build_matches_fresh(
        "user-borrow-err",
        &main_path,
        &r_borrow,
        &warm_exe,
        &fresh_exe,
    );

    fs::write(&main_path, main_v2).expect("fix borrow err -> main_v2");
    let r_after_borrow = s_edit.compile_path(&main_path, &w_opts);
    assert_eq!(r_after_borrow.status, ResultCategory::Success);
    assert_eq!(r_after_borrow.full_fallback_rebuilds, 0);
    assert!(
        r_after_borrow.reused_typeck_fns >= 2,
        "baseline preserved across Phase::Analyze error must reuse util roots immediately"
    );
    assert_build_matches_fresh(
        "user-after-borrow-fix",
        &main_path,
        &r_after_borrow,
        &warm_exe,
        &fresh_exe,
    );

    fs::write(&main_path, main_v1).expect("restore main_v1");
    let r_restore = s_edit.compile_path(&main_path, &w_opts);
    assert_eq!(r_restore.status, ResultCategory::Success);
    assert!(r_restore.cache_hit);
    assert_eq!(r_restore.full_fallback_rebuilds, 0);
    assert_build_matches_fresh(
        "user-restore",
        &main_path,
        &r_restore,
        &warm_exe,
        &fresh_exe,
    );

    let _ = fs::remove_dir_all(&dir);
}

/// Regression test for two demand-driven incremental lowering edge cases:
/// 1. A generic suspending trait impl in a sibling clean module NOT imported by
///    the dirty caller must still be treated as conservatively suspending so
///    callers emit `cancel: Some(...)` and run `defer` cancellation cleanup natively.
/// 2. `#(...)` compile-time value and type evaluation calling reused helpers in
///    a clean module must lazily recover THIR without losing suspension flags.
#[test]
fn lazy_suspending_generic_trait_impl_and_ct_eval_emit_cancel_cleanup_and_match_fresh() {
    let dir = temp_dir("lazy-cancel-and-ct");
    let sem_cache = dir.join("sem-cache");
    let obj_cache = dir.join("obj-cache");
    let warm_exe = dir.join(format!("warm{}", std::env::consts::EXE_SUFFIX));
    let fresh_exe = dir.join(format!("fresh{}", std::env::consts::EXE_SUFFIX));

    // Trait & concrete receiver live in `iface.zil`.
    fs::write(
        dir.join("iface.zil"),
        r#"
pub trait AsyncStep {
    fn step<T>(self^, x: T) -> i64;
}

pub struct Worker {
    pub base: i64,
}
"#,
    )
    .expect("write iface.zil");

    // Generic suspending trait impl lives in sibling module `provider.zil`, which
    // `dirty_caller.zil` does NOT directly import (only `main.zil` imports both).
    fs::write(
        dir.join("provider.zil"),
        r#"
import iface;

impl iface.AsyncStep for iface.Worker {
    fn step<T>(self^, x: T) -> i64 {
        let _ = x;
        yield_now();
        yield_now();
        return self.base + 100;
    }
}

pub fn make_worker(b: i64) -> iface.Worker {
    return iface.Worker { base: b };
}
"#,
    )
    .expect("write provider.zil");

    // Pure non-CT module (`has_comptime == false`) whose `ct_offset` root IS reused
    // in Phase A (`thir[ct_offset] == None`), then lazily demanded by BOTH
    // `eval_ct_type_expr` (Phase B) and `eval_ct` (Phase C)!
    fs::write(
        dir.join("pure_val.zil"),
        r#"
pub fn ct_offset(n: i64) -> i64 {
    return n * 3 + 1;
}
"#,
    )
    .expect("write pure_val.zil");

    // Compile-time Type helper module calling the reused `pure_val.ct_offset`.
    fs::write(
        dir.join("pure_ct_ty.zil"),
        r#"
import pure_val;

pub fn ct_num_ty(n: i64) -> Type {
    if pure_val.ct_offset(n) > 10 {
        return i64;
    }
    return i32;
}
"#,
    )
    .expect("write pure_ct_ty.zil");

    // Keep `dirty_caller.zil` free of `#(...)` (`has_comptime == false`) so
    // editing its private `fast_branch` leaves `main.zil` REUSED and guarantees
    // `provider.zil` is NOT in `needed_generic_mods` (forcing Phase C lazy THIR
    // recovery + conservative cancel-edge emission on `provider::Worker::step<i32>`!).
    let write_caller = |extra_bias: i64| {
        fs::write(
            dir.join("dirty_caller.zil"),
            format!(
                r#"
import iface;

fn fast_branch(x: i64) -> i64 {{
    yield_now();
    return x + {extra_bias};
}}

fn slow_with_defer<W: iface.AsyncStep>(w: W^, flag: i64~) -> i64 {{
    defer {{
        flag.* = flag.* + 40;
    }}
    return w.step.<i32>(1i32);
}}

pub fn run_race(w: iface.Worker^) -> i64 {{
    var cleaned: i64 = 0;
    let t = go {{
        return select {{
            a = slow_with_defer(w, cleaned~) => a,
            b = fast_branch(5) => b,
        }};
    }};
    let win = t.wait();
    return win + cleaned;
}}
"#
            ),
        )
        .expect("write dirty_caller.zil");
    };

    // Separate CT consumer module that evaluates `#(pure_ct_ty.ct_num_ty(4))`
    // (Phase B `eval_ct_type_expr`) and `#(pure_val.ct_offset(4))` (Phase C `eval_ct`),
    // both targeting the reused `pure_val.ct_offset`.
    let write_ct_caller = |ct_n: i64| {
        fs::write(
            dir.join("ct_caller.zil"),
            format!(
                r#"
import pure_val;
import pure_ct_ty;

pub fn ct_value() -> i64 {{
    let typed_ct: #(pure_ct_ty.ct_num_ty({ct_n})) = #(pure_val.ct_offset({ct_n}));
    return typed_ct;
}}
"#
            ),
        )
        .expect("write ct_caller.zil");
    };

    let main_path = dir.join("main.zil");
    fs::write(
        &main_path,
        r#"
import provider;
import dirty_caller;
import ct_caller;

fn main() -> i32 {
    let w = provider.make_worker(7);
    return i32(dirty_caller.run_race(w^) + ct_caller.ct_value());
}
"#,
    )
    .expect("write main.zil");

    write_caller(2);
    write_ct_caller(4);
    let mut session = CompilationSession::new();
    let w_opts = build_opts(&warm_exe, Some(&sem_cache), Some(&obj_cache));

    let r0 = session.compile_path(&main_path, &w_opts);
    assert_eq!(r0.status, ResultCategory::Success, "{:?}", r0.diagnostics);
    assert_build_matches_fresh("lazy-cancel-v0", &main_path, &r0, &warm_exe, &fresh_exe);
    let (v0_code, _) = run_bin(&warm_exe);
    // fast_branch(5) = 7, defer cleanup ran (+40), ct_offset(4) = 13 -> 60!
    assert_eq!(
        v0_code, 60,
        "expected defer cancel cleanup (+40) + fast_branch (7) + ct_offset (13) == 60"
    );

    // Edit 1: edit `dirty_caller.zil` (`has_comptime == false`).
    // `provider.zil`, `pure_val.zil`, AND `main.zil` stay reusable;
    // `provider::Worker::step<i32>` is skipped in Phase B and lazily recovered
    // in Phase C with conservative cancel-edge emission!
    write_caller(6);
    let r1 = session.compile_path(&main_path, &w_opts);
    assert_eq!(r1.status, ResultCategory::Success, "{:?}", r1.diagnostics);
    assert_eq!(
        r1.full_fallback_rebuilds, 0,
        "lazy generic suspending impl + CT eval must not trigger full fallback: {:?}",
        r1.fallback_reason
    );
    assert!(
        r1.reused_typeck_fns >= 2,
        "provider and pure_val roots must stay reused: reused={}",
        r1.reused_typeck_fns
    );
    assert!(
        r1.incremental_reuse.reinferred_roots >= 1,
        "expected lazy THIR recovery for skipped generic/CT callees: {:?}",
        r1.incremental_reuse
    );
    assert_build_matches_fresh("lazy-cancel-v1", &main_path, &r1, &warm_exe, &fresh_exe);
    let (v1_code, _) = run_bin(&warm_exe);
    // fast_branch(5) = 11, defer cleanup ran (+40), ct_offset(4) = 13 -> 64!
    assert_eq!(
        v1_code, 64,
        "incremental build MUST preserve cancel edge so defer cleanup (+40) executes on cancellation"
    );

    // Edit 2: edit `ct_caller.zil` to exercise Phase B `eval_ct_type_expr` + Phase C `eval_ct`
    // lazily recovering reused `pure_val::ct_offset` with a different constant argument (5 -> 16).
    write_ct_caller(5);
    let r2 = session.compile_path(&main_path, &w_opts);
    assert_eq!(r2.status, ResultCategory::Success, "{:?}", r2.diagnostics);
    assert_eq!(r2.full_fallback_rebuilds, 0);
    assert!(
        r2.reused_typeck_fns >= 2,
        "unrelated runtime modules must stay reused during ct_caller edit"
    );
    assert!(
        r2.incremental_reuse.reinferred_roots >= 1,
        "expected lazy THIR recovery of pure_val::ct_offset during CT eval: {:?}",
        r2.incremental_reuse
    );
    assert_build_matches_fresh("lazy-ct-v2", &main_path, &r2, &warm_exe, &fresh_exe);
    let (v2_code, _) = run_bin(&warm_exe);
    // fast_branch(5) = 11, defer cleanup (+40), ct_offset(5) = 16 -> 67!
    assert_eq!(v2_code, 67);

    let _ = fs::remove_dir_all(&dir);
}
