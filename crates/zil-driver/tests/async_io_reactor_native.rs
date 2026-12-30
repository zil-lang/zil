//! Dual-backend tests for the event-driven async I/O reactor (`async_io_wait` /
//! `async_io_close`, `spec/async.md §6–§7, §10.2–§10.4`):
//! - Positive Linux POSIX pipe/non-blocking read+write wakeups, `select` timeout
//!   disarm, explicit `Task.cancel()` quiescence, and `async_io_close` generation
//!   anti-stale-wake under fd reuse across Clang O0/O2 & LLVM-API O0/O2.
//! - Real Clang ASAN/LSAN and TSAN instrumentation on Linux when available.
//! - Compile-time safety rejections (`with sync`, `sync {}`, `defer`, `SyncOnly`).
//! - Forged-IR independent `zil-check` rejection (`AsyncIoWait` in `with sync`).
//! - Zero-overhead audit (non-I/O async emits zero reactor IR) and Win64
//!   `WSAPoll` reactor IR verification.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use zil_base::{FileId, ModuleId, ResultCategory, SourceUnit, Span, TargetProfile};
use zil_check::{CheckBudget, check_module};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
    compile_source,
};
use zil_ir::body::{
    Block, BlockId, Body, Callee, Certificate, ConstValue, FnId, FnRole, FnSig, Function, IntTy,
    IntrinsicOp, Local, LocalDecl, Module, Operand, ParamEnv, Place, ResumeMode,
    StateContractClause, Terminator, TyKind, TyTable,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-io-reactor-{name}-{}", std::process::id()));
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

#[cfg(unix)]
const LINUX_REACTOR_SUITE_SRC: &str = r#"
import std.task;

extern "C" fn pipe(fds: i32~&) -> i32;
extern "C" fn fcntl(fd: i32, cmd: i32, arg: i32) -> i32;
extern "C" fn read(fd: i32, buf: u8~&, count: usize) -> i64;
extern "C" fn write(fd: i32, buf: u8^&, count: usize) -> i64;
extern "C" fn close(fd: i32) -> i32;

const F_GETFL: i32 = 3;
const F_SETFL: i32 = 4;
const O_NONBLOCK: i32 = 2048;

fn set_nonblock(fd: i32) -> bool {
    var flags: i32 = -1;
    trust { flags = fcntl(fd, F_GETFL, 0); }
    if flags < 0 {
        return false;
    }
    var rc: i32 = -1;
    trust { rc = fcntl(fd, F_SETFL, flags | O_NONBLOCK); }
    return rc == 0;
}

fn close_fd(fd: i32) {
    async_io_close(i64(fd));
    trust { close(fd); }
}

fn read_one_async(fd: i32) -> i32 {
    var b: [u8; 1] = [0u8];
    loop {
        var n: i64 = -1i64;
        trust { n = read(fd, b[0].~&, 1usize); }
        if n == 1i64 {
            return i32(b[0]);
        }
        if n == 0i64 {
            return -2;
        }
        let ev = async_io_wait(i64(fd), 1);
        if ev < 0 {
            return -1;
        }
    }
}

fn write_all_async(fd: i32, total: i64) -> i64 {
    var chunk: Vec<u8> = Vec.new();
    var k: usize = 0usize;
    while k < 4096usize {
        chunk.push(90u8);
        k += 1usize;
    }
    var sent: i64 = 0i64;
    while sent < total {
        var rem = total - sent;
        if rem > 4096i64 {
            rem = 4096i64;
        }
        var n: i64 = -1i64;
        trust { n = write(fd, chunk[0].^&, usize(rem)); }
        if n > 0i64 {
            sent += n;
        } else {
            let ev = async_io_wait(i64(fd), 2);
            if ev < 0 {
                return -1i64;
            }
        }
    }
    return sent;
}

fn drain_all_async(fd: i32, total: i64) -> i64 {
    var buf: Vec<u8> = Vec.new();
    var k: usize = 0usize;
    while k < 4096usize {
        buf.push(0u8);
        k += 1usize;
    }
    var got: i64 = 0i64;
    while got < total {
        var n: i64 = -1i64;
        trust { n = read(fd, buf[0].~&, 4096usize); }
        if n > 0i64 {
            got += n;
        } else if n == 0i64 {
            return got;
        } else {
            let ev = async_io_wait(i64(fd), 1);
            if ev < 0 {
                return -1i64;
            }
        }
    }
    return got;
}

fn pipe_writer_task(wfd: i32, val: u8) {
    task.sleep_ms(3u64);
    var wb: [u8; 1] = [val];
    trust { write(wfd, wb[0].^&, 1usize); }
    close_fd(wfd);
}

fn pipe_reader_task(rfd: i32) -> i32 {
    let got = read_one_async(rfd);
    close_fd(rfd);
    return got;
}

// 1. Concurrent pipe read wakeups (32 concurrent pipes).
fn test_concurrent_pipe_reads() -> bool {
    var sum: i64 = 0i64;
    var ok = true;
    grp: {
        var i: i32 = 0;
        var tasks: Vec<Task<@grp, i32>> = Vec.new();
        while i < 32 {
            var fds: [i32; 2] = [-1, -1];
            var prc: i32 = -1;
            trust { prc = pipe(fds[0].~&); }
            if prc != 0 {
                return false;
            }
            let rfd = fds[0];
            let wfd = fds[1];
            if !set_nonblock(rfd) || !set_nonblock(wfd) {
                close_fd(rfd);
                close_fd(wfd);
                return false;
            }
            let val = u8(i + 1);
            let _w = go@grp pipe_writer_task(wfd, val);
            let rt = go@grp pipe_reader_task(rfd);
            tasks.push(rt);
            i += 1;
        }
        loop {
            tasks.pop() match {
                Option.Some(t) => {
                    let v = t.wait();
                    if v < 0 {
                        ok = false;
                    } else {
                        sum += i64(v);
                    }
                }
                Option.None() => { break; }
            };
        }
    }
    // 1 + 2 + ... + 32 = 528
    return ok && sum == 528i64;
}

fn bp_writer_task(wfd: i32, total: i64) -> i64 {
    let n = write_all_async(wfd, total);
    close_fd(wfd);
    return n;
}

fn bp_reader_task(rfd: i32, total: i64) -> i64 {
    task.sleep_ms(5u64);
    let n = drain_all_async(rfd, total);
    close_fd(rfd);
    return n;
}

// 2. Pipe backpressure: writer exceeds 64KB Linux pipe capacity and parks on WRITE,
//    then wakes when concurrent reader drains the pipe.
fn test_pipe_write_backpressure() -> bool {
    var fds: [i32; 2] = [-1, -1];
    var prc: i32 = -1;
    trust { prc = pipe(fds[0].~&); }
    if prc != 0 {
        return false;
    }
    let rfd = fds[0];
    let wfd = fds[1];
    if !set_nonblock(rfd) || !set_nonblock(wfd) {
        close_fd(rfd);
        close_fd(wfd);
        return false;
    }
    let total: i64 = 262144i64; // 256 KiB (> 64 KiB pipe buffer)
    var sent: i64 = 0i64;
    var got: i64 = 0i64;
    bp: {
        let wt = go@bp bp_writer_task(wfd, total);
        let rt = go@bp bp_reader_task(rfd, total);
        sent = wt.wait();
        got = rt.wait();
    }
    return sent == total && got == total;
}

// 3. select { ev = async_io_wait(rfd, 1) => ..., _ = task.sleep_ms(12) => ... }
//    verifying immediate reactor disarm on losing arm + defer quiescence.
fn test_select_timeout_disarm() -> bool {
    var fds: [i32; 2] = [-1, -1];
    var prc: i32 = -1;
    trust { prc = pipe(fds[0].~&); }
    if prc != 0 {
        return false;
    }
    let rfd = fds[0];
    let wfd = fds[1];
    if !set_nonblock(rfd) || !set_nonblock(wfd) {
        close_fd(rfd);
        close_fd(wfd);
        return false;
    }
    var winner: i32 = 0;
    select {
        ev = async_io_wait(i64(rfd), 1) => {
            winner = 100 + ev;
        }
        _ = task.sleep_ms(12u64) => {
            winner = 2;
        }
    }
    // After select timeout disarmed the reactor waiter, writing to the pipe must
    // not touch any freed select frame or crash, and subsequent read works.
    var wb: [u8; 1] = [77u8];
    trust { write(wfd, wb[0].^&, 1usize); }
    let got = read_one_async(rfd);
    close_fd(rfd);
    close_fd(wfd);
    return winner == 2 && got == 77;
}

fn cancel_reader_task(rfd: i32, cleaned: AtomicI64^) -> i32 {
    defer {
        let _ = atomic_fetch_add_ordered(cleaned, 1i64, MemoryOrder.AcqRel);
    }
    return read_one_async(rfd);
}

// 4. Explicit Task.cancel() while parked inside async_io_wait runs defer & quiesces.
fn test_explicit_cancel_quiescence() -> bool {
    var fds: [i32; 2] = [-1, -1];
    var prc: i32 = -1;
    trust { prc = pipe(fds[0].~&); }
    if prc != 0 {
        return false;
    }
    let rfd = fds[0];
    let wfd = fds[1];
    if !set_nonblock(rfd) || !set_nonblock(wfd) {
        close_fd(rfd);
        close_fd(wfd);
        return false;
    }
    let cleaned = AtomicI64.new(0i64);
    var cancelled_none = false;
    cs: {
        let t = go@cs cancel_reader_task(rfd, cleaned^);
        task.sleep_ms(8u64);
        t.cancel() match {
            Option.None() => { cancelled_none = true; }
            Option.Some(_) => { cancelled_none = false; }
        }
    }
    // Write after cancel to ensure no dangling frame pointer in reactor.
    var wb: [u8; 1] = [9u8];
    trust { write(wfd, wb[0].^&, 1usize); }
    close_fd(rfd);
    close_fd(wfd);
    return cancelled_none && atomic_load_ordered(cleaned^, MemoryOrder.Acquire) == 1i64;
}

// 5. Anti-stale-wake under async_io_close + OS close + fd number reuse.
fn test_close_generation_and_fd_reuse() -> bool {
    var iter: i32 = 0;
    while iter < 16 {
        var fds1: [i32; 2] = [-1, -1];
        var prc1: i32 = -1;
        trust { prc1 = pipe(fds1[0].~&); }
        if prc1 != 0 {
            return false;
        }
        let r1 = fds1[0];
        let w1 = fds1[1];
        if !set_nonblock(r1) || !set_nonblock(w1) {
            close_fd(r1);
            close_fd(w1);
            return false;
        }
        // Register r1 in epoll and make it readable, then immediately close.
        var b1: [u8; 1] = [1u8];
        trust { write(w1, b1[0].^&, 1usize); }
        let _ = read_one_async(r1);
        trust { write(w1, b1[0].^&, 1usize); }
        // Close r1 BEFORE draining the newly written byte (so epoll edge may be in flight).
        close_fd(r1);
        close_fd(w1);

        // Immediately open a fresh pipe (OS typically reuses r1's fd integer).
        var fds2: [i32; 2] = [-1, -1];
        var prc2: i32 = -1;
        trust { prc2 = pipe(fds2[0].~&); }
        if prc2 != 0 {
            return false;
        }
        let r2 = fds2[0];
        let w2 = fds2[1];
        if !set_nonblock(r2) || !set_nonblock(w2) {
            close_fd(r2);
            close_fd(w2);
            return false;
        }
        // r2 has NO data written yet: select must time out (no stale wake from r1).
        var timed_out = false;
        select {
            _ = async_io_wait(i64(r2), 1) => {
                timed_out = false;
            }
            _ = task.sleep_ms(5u64) => {
                timed_out = true;
            }
        }
        close_fd(r2);
        close_fd(w2);
        if !timed_out {
            return false;
        }
        iter += 1;
    }
    return true;
}

fn main() -> i32 {
    if !test_concurrent_pipe_reads() { return 1; }
    if !test_pipe_write_backpressure() { return 2; }
    if !test_select_timeout_disarm() { return 3; }
    if !test_explicit_cancel_quiescence() { return 4; }
    if !test_close_generation_and_fd_reuse() { return 5; }
    return 0;
}
"#;

#[cfg(unix)]
#[test]
fn linux_io_reactor_pipe_read_write_cancel_timeout_and_anti_stale_wake() {
    let dir = temp_dir("linux-suite");
    let entry = dir.join("io_reactor_suite.zil");
    std::fs::write(&entry, LINUX_REACTOR_SUITE_SRC).expect("write suite");

    for (cfg_label, backend, opt) in backend_configs() {
        let exe = dir.join(format!("suite_{cfg_label}"));
        let mut session = CompilationSession::new();
        let report = session.compile_path(
            &entry,
            &CompileOptions {
                stop_after: Stage::Build,
                optimization: opt,
                backend,
                output: Some(exe.clone()),
                codegen: CodegenOptions { units: 1, jobs: 1 },
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "io_reactor_suite ({cfg_label}) build failed: {:?}",
            report.diagnostics
        );
        let output = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run io_reactor_suite");
        assert_eq!(
            output.status.code(),
            Some(0),
            "io_reactor_suite ({cfg_label}) exited with {:?}\nstdout: {}\nstderr: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
fn clang_supports_sanitizer(flag: &str) -> bool {
    let dir = std::env::temp_dir().join(format!(
        "zil-io-san-probe-{}-{}",
        flag.replace('=', "_"),
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&dir);
    let c_path = dir.join("probe.c");
    let exe_path = dir.join("probe");
    let _ = std::fs::write(&c_path, "int main(void) { return 0; }\n");
    let ok = Command::new("clang")
        .arg(flag)
        .arg(&c_path)
        .arg("-o")
        .arg(&exe_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let _ = std::fs::remove_dir_all(&dir);
    ok
}

#[cfg(target_os = "linux")]
#[test]
fn linux_io_reactor_asan_and_tsan_clean() {
    let dir = temp_dir("linux-sanitizers");
    let entry = dir.join("io_san.zil");
    std::fs::write(&entry, LINUX_REACTOR_SUITE_SRC).expect("write source");
    let ir_out = dir.join("io_san");
    let mut session = CompilationSession::new();
    let report = session.compile_path(
        &entry,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            clang: Some(PathBuf::from("/bin/true")),
            output: Some(ir_out.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        report.status,
        ResultCategory::Success,
        "IR emit failed: {:?}",
        report.diagnostics
    );
    let ll_path = PathBuf::from(format!("{}.ll", ir_out.display()));
    assert!(ll_path.exists(), "missing emitted IR {}", ll_path.display());

    let mut ran_count = 0usize;
    for (name, flag, extra_env) in [
        (
            "asan",
            "-fsanitize=address",
            Some(("ASAN_OPTIONS", "detect_leaks=1")),
        ),
        (
            "tsan",
            "-fsanitize=thread",
            Some(("TSAN_OPTIONS", "halt_on_error=1")),
        ),
    ] {
        if !clang_supports_sanitizer(flag) {
            continue;
        }
        let san_exe = dir.join(format!("io_{name}"));
        let cc = Command::new("clang")
            .args(["-O1", "-g", flag, "-Wno-override-module"])
            .arg(&ll_path)
            .args(["-lpthread", "-lm", "-o"])
            .arg(&san_exe)
            .output()
            .expect("invoke clang sanitizer");
        assert!(
            cc.status.success(),
            "clang {flag} failed:\n{}",
            String::from_utf8_lossy(&cc.stderr)
        );
        let mut cmd = Command::new(&san_exe);
        cmd.stdin(Stdio::null());
        if let Some((k, v)) = extra_env {
            cmd.env(k, v);
        }
        let run = cmd.output().expect("run sanitizer binary");
        assert_eq!(
            run.status.code(),
            Some(0),
            "{name} failed with {:?}\nstdout: {}\nstderr: {}",
            run.status.code(),
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
        ran_count += 1;
    }
    assert!(
        ran_count > 0,
        "expected clang with ASAN or TSAN runtime on Linux test host"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn io_reactor_negative_sync_defer_and_synconly_rejected() {
    let cases = [
        (
            "with_sync_rejects_async_io_wait",
            r#"
fn bad(fd: i64) -> i32 with sync {
    return async_io_wait(fd, 1);
}
fn main() -> i32 { return bad(0i64); }
"#,
        ),
        (
            "sync_block_rejects_async_io_wait",
            r#"
fn bad(fd: i64) -> i32 {
    return sync {
        async_io_wait(fd, 1)
    };
}
fn main() -> i32 { return bad(0i64); }
"#,
        ),
        (
            "defer_rejects_async_io_wait",
            r#"
fn bad(fd: i64) -> i32 {
    defer {
        let _ = async_io_wait(fd, 1);
    }
    return 0;
}
fn main() -> i32 { return bad(0i64); }
"#,
        ),
        (
            "synconly_held_across_async_io_wait_rejected",
            r#"
fn bad(fd: i64) -> i32 {
    mutex_create(1i64) match {
        .ok(m) => {
            var g = mutex_lock(m^);
            let ev = async_io_wait(fd, 1);
            let v = mutex_value(g~).*;
            mutex_unlock(g);
            return ev + i32(v);
        },
        .err(_) => { return 0; },
    };
}
fn main() -> i32 { return bad(0i64); }
"#,
        ),
    ];

    for (name, src) in cases {
        let unit = SourceUnit::new(FileId(0), ModuleId(0), format!("{name}.zil"), src);
        let report = compile_source(
            &unit,
            &CompileOptions {
                stop_after: Stage::Verify,
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            report.status,
            ResultCategory::SafeReject,
            "{name} must be SafeReject, got {:?}: {:?}",
            report.status,
            report.diagnostics
        );
        if name == "synconly_held_across_async_io_wait_rejected" {
            let joined = format!("{:?}", report.diagnostics);
            assert!(
                joined.contains("cannot be held live across a suspend point"),
                "expected SyncOnly-across-suspend diagnostic, got: {joined}"
            );
        }
    }

    // Positive control: identical `MutexGuard` usage WITHOUT `async_io_wait` passes Verify.
    let pos_unit = SourceUnit::new(
        FileId(0),
        ModuleId(0),
        "pos_synconly_without_async_io_wait.zil",
        r#"
fn good() -> i32 {
    mutex_create(1i64) match {
        .ok(m) => {
            var g = mutex_lock(m^);
            let v = mutex_value(g~).*;
            mutex_unlock(g);
            return i32(v);
        },
        .err(_) => { return 0; },
    };
}
fn main() -> i32 { return good(); }
"#,
    );
    let pos_report = compile_source(
        &pos_unit,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        pos_report.status,
        ResultCategory::Success,
        "positive control for MutexGuard without async_io_wait must pass Verify: {:?}",
        pos_report.diagnostics
    );
}

#[test]
fn io_reactor_forged_ir_with_sync_rejected_by_zil_check() {
    let mut tys = TyTable::new();
    let i32_ty = tys.intern(TyKind::Int(IntTy::I32));
    let i64_ty = tys.intern(TyKind::Int(IntTy::I64));

    // Forge a Body IR function claiming `with sync` (`StateContractClause::SyncOnly`)
    // that directly calls `IntrinsicOp::AsyncIoWait` — zil-check must reject it
    // without trusting any frontend/solver certificate.
    let body = Body {
        param_count: 1,
        locals: vec![
            LocalDecl {
                ty: i64_ty,
                name: Some("fd".to_string()),
            },
            LocalDecl {
                ty: i32_ty,
                name: Some("ev".to_string()),
            },
        ],
        captures: vec![],
        closure: None,
        result: i32_ty,
        param_env: ParamEnv::default(),
        drop_flags: vec![],
        blocks: vec![
            Block {
                instructions: vec![],
                terminator: Terminator::Call {
                    callee: Callee::Intrinsic(IntrinsicOp::AsyncIoWait),
                    args: vec![
                        Operand::Copy(Place::local(Local(0))),
                        Operand::Const(ConstValue::Int {
                            ty: IntTy::I32,
                            bits: 1,
                        }),
                    ],
                    dest: Place::local(Local(1)),
                    target: BlockId(1),
                    cancel: None,
                },
                terminator_span: Span::new(FileId(0), 0, 1),
            },
            Block {
                instructions: vec![],
                terminator: Terminator::Return {
                    value: Operand::Copy(Place::local(Local(1))),
                },
                terminator_span: Span::new(FileId(0), 1, 2),
            },
        ],
    };

    let func = Function {
        name: "forged_sync_io".to_string(),
        sig: FnSig {
            params: vec![i64_ty],
            result: i32_ty,
            type_params: 0,
            region_params: 0,
            role: FnRole::Normal,
            resume_mode: ResumeMode::Local,
            state_contracts: vec![StateContractClause::SyncOnly],
        },
        body,
    };
    let module = Module {
        target: zil_ir::body::ModuleTargetHeader::default(),
        tys,
        functions: vec![func],
        foreigns: vec![],
        statics: vec![],
        dyn_impls: vec![],
    };

    let err = check_module(
        module,
        &Certificate::default(),
        CheckBudget { steps: 100_000 },
    )
    .expect_err("zil-check must reject forged AsyncIoWait inside with_sync function");
    assert_eq!(err.function, FnId(0));
}

#[cfg(unix)]
#[test]
fn io_reactor_zero_cost_when_unused_and_win64_ir_audit() {
    let dir = temp_dir("ir-audit");

    // 1. Non-I/O async program must emit ZERO reactor/epoll/WSAPoll IR.
    let non_io_src = r#"
import std.task;
fn sleeper() -> i32 {
    task.sleep_ms(1u64);
    return 42;
}
fn main() -> i32 {
    var x: i32 = 0;
    s: {
        let t = go@s sleeper();
        x = t.wait();
    }
    return x - 42;
}
"#;
    let non_io_out = dir.join("non_io");
    let non_io_unit = SourceUnit::new(FileId(0), ModuleId(0), "non_io.zil", non_io_src);
    let non_io_rep = compile_source(
        &non_io_unit,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            clang: Some(PathBuf::from("/bin/true")),
            output: Some(non_io_out.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        non_io_rep.status,
        ResultCategory::Success,
        "non_io IR emit failed: {:?}",
        non_io_rep.diagnostics
    );
    let non_io_ir =
        std::fs::read_to_string(format!("{}.ll", non_io_out.display())).expect("read non_io.ll");
    for forbidden in [
        "@__zil_async_io_arm",
        "@__zil_async_io_poll",
        "@__zil_async_io_disarm",
        "@__zil_async_io_close",
        "@epoll_create1",
        "@epoll_wait",
        "@WSAPoll",
    ] {
        assert!(
            !non_io_ir.contains(forbidden),
            "non-I/O async build must not emit {forbidden}"
        );
    }

    // 2. Win64 target program using async_io_wait + async_io_close must emit valid
    //    Winsock2 WSAPoll reactor IR with zero Linux epoll symbols and pass clang
    //    LLVM IR verification for x86_64-pc-windows-msvc.
    let win_src = r#"
import std.task;
fn wait_sock(sock: i64) -> i32 {
    let ev = async_io_wait(sock, 1);
    async_io_close(sock);
    return ev;
}
fn main() -> i32 {
    var out: i32 = 0;
    s: {
        let t = go@s wait_sock(-1i64);
        out = t.wait();
    }
    return out;
}
"#;
    let win_out = dir.join("win_io.exe");
    let win_unit = SourceUnit::new(FileId(0), ModuleId(0), "win_io.zil", win_src);
    let win_rep = compile_source(
        &win_unit,
        &CompileOptions {
            stop_after: Stage::Build,
            target: TargetProfile::windows_x64_llvm(),
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            clang: Some(PathBuf::from("/bin/true")),
            output: Some(win_out.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        win_rep.status,
        ResultCategory::Success,
        "Win64 io reactor IR emit failed: {:?}",
        win_rep.diagnostics
    );
    let win_ll = PathBuf::from(format!("{}.ll", win_out.display()));
    let win_ir = std::fs::read_to_string(&win_ll).expect("read win_io.exe.ll");
    assert!(win_ir.contains("target triple = \"x86_64-pc-windows-msvc\""));
    for required in [
        "@WSAPoll",
        "@WSAStartup",
        "@ioctlsocket",
        "@realloc",
        "@__zil_io_chunks",
        "@__zil_io_ent_lock",
        "@__zil_async_waker_wake_batch",
        "1048576",
        "@__zil_async_io_arm",
        "@__zil_async_io_poll",
        "@__zil_async_io_disarm",
        "@__zil_async_io_close",
    ] {
        assert!(
            win_ir.contains(required),
            "Win64 io reactor IR missing {required}"
        );
    }
    for forbidden in [
        "@epoll_create1",
        "@epoll_ctl",
        "@epoll_wait",
        "@eventfd",
        "calloc(i64 16384, i64 80",
        "calloc(i64 16385",
    ] {
        assert!(
            !win_ir.contains(forbidden),
            "Win64 io reactor IR must not contain {forbidden}"
        );
    }
    // Also validate Linux io_reactor IR through the structured LLVM-API builder.
    let linux_out = dir.join("linux_io");
    let linux_unit = SourceUnit::new(FileId(0), ModuleId(0), "linux_io.zil", win_src);
    let linux_rep = compile_source(
        &linux_unit,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            clang: Some(PathBuf::from("/bin/true")),
            output: Some(linux_out.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        linux_rep.status,
        ResultCategory::Success,
        "Linux io reactor IR emit failed: {:?}",
        linux_rep.diagnostics
    );
    let linux_ir =
        std::fs::read_to_string(format!("{}.ll", linux_out.display())).expect("read linux_io.ll");
    for required in [
        "@__zil_io_chunks",
        "@__zil_io_fd_chunks",
        "@__zil_io_ent_lock",
        "@__zil_io_poll_once",
        "@__zil_async_waker_wake_batch_local",
        "1048576",
    ] {
        assert!(
            linux_ir.contains(required),
            "Linux io reactor IR missing {required}"
        );
    }
    for forbidden in ["@__zil_io_reactor_thread", "calloc(i64 16384"] {
        assert!(
            !linux_ir.contains(forbidden),
            "Linux io reactor IR must not contain {forbidden}"
        );
    }
    zil_backend_llvm::preflight_structured_ir(
        &linux_ir,
        "x86_64-unknown-linux-gnu",
        "linux-io-reactor-preflight",
    )
    .expect("Linux io_reactor IR must pass full zil-llvm-api preflight validation");

    // Validate Win64 io_reactor IR through the structured LLVM-API builder + validator too!
    zil_backend_llvm::preflight_structured_ir(
        &win_ir,
        "x86_64-pc-windows-msvc",
        "win64-io-reactor-preflight",
    )
    .expect("Win64 io_reactor IR must pass full zil-llvm-api preflight validation");

    // Verify Win64 IR parses, type-checks, and lowers cleanly in clang/LLVM!
    let obj_path = dir.join("win_io.obj");
    let check = Command::new("clang")
        .args([
            "-x",
            "ir",
            "--target=x86_64-pc-windows-msvc",
            "-O2",
            "-c",
            "-Wno-override-module",
        ])
        .arg(&win_ll)
        .args(["-o"])
        .arg(&obj_path)
        .output()
        .expect("verify win64 IR with clang");
    assert!(
        check.status.success(),
        "Win64 io reactor LLVM IR verification failed:\n{}",
        String::from_utf8_lossy(&check.stderr)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_io_reactor_multichunk_20k_cycles_and_detached_recycling() {
    let dir = temp_dir("linux-multichunk-20k-detached");
    let src = r#"
import std.task;

extern "C" fn pipe2(fds: i32~&, flags: i32) -> i32;
extern "C" fn dup2(oldfd: i32, newfd: i32) -> i32;
extern "C" fn read(fd: i32, buf: u8~&, count: usize) -> i64;
extern "C" fn write(fd: i32, buf: u8^&, count: usize) -> i64;
extern "C" fn close(fd: i32) -> i32;
extern "C" fn getrlimit(res: i32, rlim: i64~&) -> i32;
extern "C" fn setrlimit(res: i32, rlim: i64^&) -> i32;

fn raise_nofile_if_possible(target: i64) -> i64 {
    // RLIMIT_NOFILE = 7 on Linux x86_64: struct rlimit { rlim_cur: u64, rlim_max: u64 }
    var rlim: [i64; 2] = [0i64, 0i64];
    var rc: i32 = -1;
    trust { rc = getrlimit(7, rlim[0].~&); }
    if rc != 0 { return 1024i64; }
    var desired = target;
    if desired > rlim[1] { desired = rlim[1]; }
    if desired > rlim[0] {
        rlim[0] = desired;
        trust { rc = setrlimit(7, rlim[0].^&); }
        if rc == 0 { return desired; }
    }
    return rlim[0];
}

// Part A: Place pipe fds above chunk boundaries (> 1024, > 2048) via dup2 to
// exercise multi-chunk `@__zil_io_fd_chunks` lookup and cleanup.
fn test_multichunk_high_fd(nofile_lim: i64) -> i32 {
    var target_fd: i32 = 2500;
    if nofile_lim <= 2600i64 {
        target_fd = i32(nofile_lim) - 64;
    }
    if target_fd < 128 { return 1; }

    var fds: [i32; 2] = [-1, -1];
    var rc: i32 = -1;
    // O_NONBLOCK(2048) | O_CLOEXEC(524288) = 526336
    trust { rc = pipe2(fds[0].~&, 526336); }
    if rc != 0 { return 2; }
    var hi_r: i32 = -1;
    trust { hi_r = dup2(fds[0], target_fd); }
    trust { close(fds[0]); }
    if hi_r != target_fd {
        trust { close(fds[1]); }
        return 3;
    }
    let wfd = fds[1];
    var got_byte: u8 = 0u8;
    s: {
        let writer = go@s {
            task.sleep_ms(2u64);
            var b: [u8; 1] = [99u8];
            trust { write(wfd, b[0].^&, 1usize); }
        };
        let ev = async_io_wait(i64(hi_r), 1);
        if ev <= 0 {
            writer.wait();
            async_io_close(i64(hi_r));
            trust { close(hi_r); close(wfd); }
            return 4;
        }
        var out: [u8; 1] = [0u8];
        var n: i64 = -1i64;
        trust { n = read(hi_r, out[0].~&, 1usize); }
        if n == 1i64 { got_byte = out[0]; }
        writer.wait()
    }
    async_io_close(i64(hi_r));
    trust { close(hi_r); close(wfd); }
    if got_byte != 99u8 { return 5; }
    return 0;
}

// Part B: 20,000 (> 16,384) register/wait/close cycles proving slot recycling,
// epoch monotonicity, and zero fd leaks.
fn test_20k_io_cycles() -> i32 {
    var probe0: [i32; 2] = [-1, -1];
    var rc0: i32 = -1;
    trust { rc0 = pipe2(probe0[0].~&, 526336); }
    if rc0 != 0 { return 10; }
    let base_fd = probe0[0];
    trust { close(probe0[0]); close(probe0[1]); }

    var round: i32 = 0;
    while round < 20000 {
        var p: [i32; 2] = [-1, -1];
        var r: i32 = -1;
        trust { r = pipe2(p[0].~&, 526336); }
        if r != 0 { return 11; }
        var msg: [u8; 1] = [u8(round & 255)];
        trust { write(p[1], msg[0].^&, 1usize); }
        // Register + close every cycle; every 500th cycle also parks on empty pipe.
        if (round % 500) == 0 {
            var tmp: [u8; 1] = [0u8];
            trust { read(p[0], tmp[0].~&, 1usize); }
            let rfd = p[0];
            let wfd = p[1];
            let ch: task.Chan<i32> = task.Chan.new(1i64);
            w: {
                let t = go@w {
                    let _ = ch.recv();
                    var b: [u8; 1] = [77u8];
                    trust { write(wfd, b[0].^&, 1usize); }
                };
                let _ = ch.send(1);
                let ev = async_io_wait(i64(rfd), 1);
                if ev <= 0 {
                    t.wait();
                    async_io_close(i64(rfd));
                    trust { close(rfd); close(wfd); }
                    return 12;
                }
                var out: [u8; 1] = [0u8];
                var n: i64 = -1i64;
                trust { n = read(rfd, out[0].~&, 1usize); }
                t.wait();
                if n != 1i64 || out[0] != 77u8 {
                    async_io_close(i64(rfd));
                    trust { close(rfd); close(wfd); }
                    return 13;
                }
            }
            async_io_close(i64(rfd));
            trust { close(rfd); close(wfd); }
        } else {
            // Fast immediate-ready epoll registration + close cycle (>16,384 unique cycles).
            let ev = async_io_wait(i64(p[0]), 1);
            async_io_close(i64(p[0]));
            trust { close(p[0]); close(p[1]); }
            if ev <= 0 { return 14; }
        }
        round += 1;
    }

    var probe1: [i32; 2] = [-1, -1];
    var rc1: i32 = -1;
    trust { rc1 = pipe2(probe1[0].~&, 526336); }
    if rc1 != 0 { return 15; }
    let end_fd = probe1[0];
    trust { close(probe1[0]); close(probe1[1]); }
    if end_fd != base_fd { return 16; }
    return 0;
}

// Part C: 20,000 detached `let _ = go@conns ...` tasks inside a single long-lived
// scope verifying detached block recycling (bounded memory + exact count).
fn detached_worker(done_cnt: AtomicI64^, v: i64) {
    yield_now();
    let _ = atomic_fetch_add_ordered(done_cnt, v, MemoryOrder.AcqRel);
}

fn test_20k_detached_recycling() -> i32 {
    let done_cnt = AtomicI64.new(0i64);
    conns: {
        var wave: i64 = 0i64;
        while wave < 200i64 {
            var i: i64 = 0i64;
            while i < 100i64 {
                let _ = go@conns detached_worker(done_cnt^, 1i64);
                i += 1i64;
            }
            let target = (wave + 1i64) * 100i64;
            while atomic_load_ordered(done_cnt^, MemoryOrder.Acquire) < target {
                yield_now();
            }
            wave += 1i64;
        }
    }
    if atomic_load_ordered(done_cnt^, MemoryOrder.Acquire) != 20000i64 {
        return 20;
    }
    return 0;
}

fn main() -> i32 {
    let lim = raise_nofile_if_possible(4096i64);
    let r1 = test_multichunk_high_fd(lim);
    if r1 != 0 { return r1; }
    let r2 = test_20k_io_cycles();
    if r2 != 0 { return r2; }
    let r3 = test_20k_detached_recycling();
    if r3 != 0 { return r3; }
    return 0;
}
"#;
    for (label, backend, opt) in backend_configs() {
        let exe = dir.join(format!("mc_{label}"));
        let unit = SourceUnit::new(FileId(0), ModuleId(0), "mc.zil", src);
        let rep = compile_source(
            &unit,
            &CompileOptions {
                stop_after: Stage::Build,
                optimization: opt,
                backend,
                output: Some(exe.clone()),
                codegen: CodegenOptions { units: 1, jobs: 1 },
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            rep.status,
            ResultCategory::Success,
            "multichunk_20k_detached ({label}) build failed: {:?}",
            rep.diagnostics
        );
        let run = Command::new(&exe)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run multichunk_20k_detached");
        assert_eq!(
            run.status.code(),
            Some(0),
            "multichunk_20k_detached ({label}) failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
    }

    // Also run under ASAN/LSAN and TSAN on Linux!
    let ll_out = dir.join("mc_san");
    let unit = SourceUnit::new(FileId(0), ModuleId(0), "mc_san.zil", src);
    let rep = compile_source(
        &unit,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            clang: Some(PathBuf::from("/bin/true")),
            output: Some(ll_out.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(rep.status, ResultCategory::Success, "{:?}", rep.diagnostics);
    let ll_path = PathBuf::from(format!("{}.ll", ll_out.display()));
    for (label, flag) in [
        ("asan", "-fsanitize=address"),
        ("tsan", "-fsanitize=thread"),
    ] {
        let bin = dir.join(format!("mc_{label}"));
        let build = Command::new("clang")
            .args([
                "-O1",
                flag,
                "-fno-omit-frame-pointer",
                "-Wno-override-module",
            ])
            .arg(&ll_path)
            .args(["-o"])
            .arg(&bin)
            .args(["-pthread", "-lm"])
            .output()
            .expect("invoke clang sanitizer");
        assert!(
            build.status.success(),
            "clang {flag} failed:\n{}",
            String::from_utf8_lossy(&build.stderr)
        );
        let run = Command::new(&bin)
            .env("ASAN_OPTIONS", "detect_leaks=1:halt_on_error=1")
            .env("TSAN_OPTIONS", "halt_on_error=1")
            .output()
            .expect("run sanitizer binary");
        assert_eq!(
            run.status.code(),
            Some(0),
            "multichunk_20k_detached ({label}) failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
