//! Windows x64 concurrency and stackless async verification suite.
//!
//! Covers:
//! - Win32 `SRWLOCK` (`Mutex<T>` / affine `MutexGuard` contention + owned Drop)
//! - UCRT `_beginthreadex` + Win32 `WaitForSingleObject` / `CloseHandle` (`blocking()`)
//! - Stackless `go` / `yield_now()` / `select` / `t.cancel()` / `t.wait()` + `f64`
//!   preservation across suspend points without Win32 Fibers
//! - Paired concurrency/async safety negatives rejected before `Codegen`

use zil_backend_llvm::{NativeBackend, emit_verified_body_for_target};
use zil_base::{FileId, ModuleId, ResultCategory, SourceUnit, TargetProfile};
use zil_driver::body_pipeline::verify_body_program;
use zil_driver::{CompileOptions, Stage, compile_source};

#[cfg(target_os = "windows")]
use std::path::PathBuf;
#[cfg(target_os = "windows")]
use std::process::{Command, Stdio};
#[cfg(target_os = "windows")]
use zil_driver::{CodegenOptions, CompilationSession, Optimization};

const WIN64_MUTEX_OWNED_RESOURCE_PROGRAM: &str = r#"
extern "C" fn win32_obs_drop(tag: i32);
extern "C" fn win32_obs_total() -> i32;

struct Vault {
    val: i32,
}

impl Drop for Vault {
    fn drop(self~) {
        unsafe { win32_obs_drop(self.val); }
    }
}

struct SharedBox {
    bytes: Vec<u8>,
    pub count: i32,
}

fn worker(m: Mutex<SharedBox>^) -> i32 {
    var g = mutex_lock(m);
    let p = mutex_value(g~);
    p.count = p.count + 15;
    let out = p.count;
    mutex_unlock(g);
    return out;
}

fn main() -> i32 {
    var local_val: i32 = 0;
    mutex_create(Vault { val: 11 }) match {
        .ok(mv) => {
            var gv = mutex_lock(mv^);
            let pv = mutex_value(gv~);
            pv.val = pv.val + 11;
            local_val = pv.val;
            mutex_unlock(gv)
        }
        .err(_) => { local_val = 0; }
    };

    var sum: i32 = 0;
    let buf: Vec<u8> = Vec.new();
    mutex_create(SharedBox { bytes: buf, count: 7 }) match {
        .ok(m) => {
            let r1 = blocking(() => worker(m^));
            sum = r1 + 5;
        }
        .err(_) => { sum = 0; }
    };

    var drops: i32 = 0;
    unsafe { drops = win32_obs_total(); }
    if drops != local_val {
        return 1;
    }
    return sum + drops;
}
"#;

const WIN64_MUTEX_SRWLOCK_CONTENTION_PROGRAM: &str = r#"
fn hammer(cell: Mutex<i32>^) -> i32 {
    var i: i32 = 0;
    while i < 500 {
        var g = mutex_lock(cell);
        let p = mutex_value(g~);
        p.* = p.* + 1;
        mutex_unlock(g);
        i = i + 1;
    }
    return 0;
}

fn main() -> i32 {
    mutex_create(0) match {
        .ok(cell) => {
            let t = go blocking(() => hammer(cell^));
            let r2 = hammer(cell^);
            let r1 = t.wait();
            if r1 != 0 || r2 != 0 {
                return 2;
            }
            var g = mutex_lock(cell^);
            let p = mutex_value(g~);
            let total = p.*;
            mutex_unlock(g);
            if total == 1000 {
                return 0;
            }
            return 3;
        }
        .err(_) => { return 1; }
    };
}
"#;

const WIN64_STACKLESS_FP_AND_CANCEL_PROGRAM: &str = r#"
fn compute_fp(seed: f64) -> i32 {
    var acc: f64 = seed;
    yield_now();
    acc = acc * 2.0 + 1.5;
    yield_now();
    acc = acc + 0.5;
    return i32(acc);
}

fn cancellable() -> i32 {
    var i: i32 = 0;
    while i < 10 {
        yield_now();
        if is_cancelled() {
            return 7;
        }
        i = i + 1;
    }
    return 99;
}

fn main() -> i32 {
    let t1 = go compute_fp(10.0);
    let t2 = go cancellable();
    let c = t2.cancel();
    let v1 = t1.wait();
    var cancelled_ok: bool = false;
    c match {
        Option.Some(v) => { cancelled_ok = v == 7; }
        Option.None() => { cancelled_ok = true; }
    };
    if v1 == 22 && cancelled_ok {
        return 0;
    }
    return 1;
}
"#;

const WIN64_STACKLESS_SELECT_AND_STRESS_PROGRAM: &str = r#"
fn fast_task(x: i32) -> i32 {
    yield_now();
    return x + 1;
}

fn slow_task(x: i32) -> i32 {
    yield_now();
    yield_now();
    return x + 100;
}

fn main() -> i32 {
    var acc: i32 = 0;
    var round: i32 = 0;
    while round < 40 {
        let a = go fast_task(round);
        let b = go slow_task(round);
        let won = select {
            v = a.wait() => v,
            v = b.wait() => v,
        };
        if won >= 0 {
            acc = acc + 1;
        }
        round = round + 1;
    }
    if acc == 40 {
        return 0;
    }
    return 1;
}
"#;

#[test]
fn win64_stackless_concurrency_emits_win32_without_posix_or_fibers() {
    let target = TargetProfile::windows_x64_llvm();
    for (name, src) in [
        ("mutex_owned", WIN64_MUTEX_OWNED_RESOURCE_PROGRAM),
        ("srwlock_contention", WIN64_MUTEX_SRWLOCK_CONTENTION_PROGRAM),
        ("stackless_fp_cancel", WIN64_STACKLESS_FP_AND_CANCEL_PROGRAM),
        (
            "stackless_select_stress",
            WIN64_STACKLESS_SELECT_AND_STRESS_PROGRAM,
        ),
    ] {
        let verified = verify_body_program(&[(name, src)])
            .unwrap_or_else(|e| panic!("verify {name} failed: {e:?}"));
        let ir = emit_verified_body_for_target(&verified, true, &target.triple)
            .unwrap_or_else(|e| panic!("emit {name} failed: {e:?}"));
        assert!(
            ir.contains("target triple = \"x86_64-pc-windows-msvc\""),
            "{name} must target x86_64-pc-windows-msvc"
        );
        for forbidden in [
            "@pthread_create",
            "@pthread_join",
            "@pthread_mutex_init",
            "@getcontext",
            "@makecontext",
            "@swapcontext",
            "@ConvertThreadToFiber",
            "@CreateFiberEx",
            "@SwitchToFiber",
            "@DeleteFiber",
        ] {
            assert!(
                !ir.contains(forbidden),
                "{name} Win64 IR must not contain POSIX or retired fiber symbol {forbidden}"
            );
        }
    }
}

#[test]
fn win64_concurrency_safety_negatives_rejected_before_codegen() {
    let cases = [
        (
            "win64_sync_yield_reject.zil",
            r#"
fn main() -> i32 {
    sync { yield_now() }
    return 0;
}
"#,
        ),
        (
            "win64_blocking_yield_reject.zil",
            r#"
fn helper() { yield_now(); }
fn main() -> i32 {
    return blocking(() => { helper(); return 1; });
}
"#,
        ),
        (
            "win64_not_send_blocking_reject.zil",
            r#"
struct LocalOnly { v: i32, }
impl !Send for LocalOnly {}
fn worker(x: LocalOnly) -> i32 { return x.v; }
fn main() -> i32 {
    let lo = LocalOnly { v: 7 };
    return blocking(() => worker(lo));
}
"#,
        ),
    ];

    for (name, src) in cases {
        let unit = SourceUnit::new(FileId(1), ModuleId(1), name, src);
        let opts = CompileOptions {
            stop_after: Stage::Build,
            target: TargetProfile::windows_x64_llvm(),
            backend: NativeBackend::Clang,
            ..CompileOptions::default()
        };
        let report = compile_source(&unit, &opts);
        assert_eq!(
            report.status,
            ResultCategory::SafeReject,
            "{name} must be rejected before codegen, got {:?}: {:?}",
            report.status,
            report.diagnostics
        );
    }
}

#[cfg(target_os = "windows")]
mod windows_native {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("zil-win64-async-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn dual_backends() -> Vec<NativeBackend> {
        let mut out = vec![NativeBackend::Clang];
        #[cfg(feature = "llvm-api")]
        {
            out.push(NativeBackend::LlvmApi);
        }
        out
    }

    fn build_and_run_o0_o2(
        dir: &std::path::Path,
        entry: &std::path::Path,
        c_files: &[PathBuf],
    ) -> i32 {
        let mut last_code = -1;
        for backend in dual_backends() {
            for opt in [Optimization::O0, Optimization::O2] {
                let exe = dir.join(format!("app-{}-{opt:?}.exe", backend.name()));
                let mut session = CompilationSession::new();
                let report = session.compile_path(
                    entry,
                    &CompileOptions {
                        stop_after: Stage::Build,
                        optimization: opt,
                        backend,
                        target: TargetProfile::windows_x64_llvm(),
                        output: Some(exe.clone()),
                        extra_c_sources: c_files.to_vec(),
                        codegen: CodegenOptions { units: 1, jobs: 1 },
                        ..CompileOptions::default()
                    },
                );
                assert_eq!(
                    report.status,
                    ResultCategory::Success,
                    "Win64 build failed ({backend:?}, {opt:?}): {:?}",
                    report.diagnostics
                );
                let out = Command::new(&exe)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .output()
                    .expect("run win64 exe");
                last_code = out.status.code().unwrap_or(-1);
            }
        }
        last_code
    }

    #[test]
    fn win64_stackless_async_and_mutex_execute_natively() {
        let dir = temp_dir("native");
        let obs_c = dir.join("obs.c");
        std::fs::write(
            &obs_c,
            r#"
#include <stdint.h>
static int32_t g_total = 0;
void win32_obs_drop(int32_t tag) { g_total += tag; }
int32_t win32_obs_total(void) { return g_total; }
"#,
        )
        .expect("write obs.c");

        let e1 = dir.join("mutex_owned.zil");
        std::fs::write(&e1, WIN64_MUTEX_OWNED_RESOURCE_PROGRAM).expect("write");
        assert_eq!(build_and_run_o0_o2(&dir, &e1, &[obs_c]), 49);

        let e2 = dir.join("srwlock.zil");
        std::fs::write(&e2, WIN64_MUTEX_SRWLOCK_CONTENTION_PROGRAM).expect("write");
        assert_eq!(build_and_run_o0_o2(&dir, &e2, &[]), 0);

        let e3 = dir.join("fp_cancel.zil");
        std::fs::write(&e3, WIN64_STACKLESS_FP_AND_CANCEL_PROGRAM).expect("write");
        assert_eq!(build_and_run_o0_o2(&dir, &e3, &[]), 0);

        let e4 = dir.join("select_stress.zil");
        std::fs::write(&e4, WIN64_STACKLESS_SELECT_AND_STRESS_PROGRAM).expect("write");
        assert_eq!(build_and_run_o0_o2(&dir, &e4, &[]), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
