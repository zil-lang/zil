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
    unsafe { flags = fcntl(fd, F_GETFL, 0); }
    if flags < 0 {
        return false;
    }
    var rc: i32 = -1;
    unsafe { rc = fcntl(fd, F_SETFL, flags | O_NONBLOCK); }
    return rc == 0;
}

fn close_fd(fd: i32) {
    async_io_close(i64(fd));
    unsafe { close(fd); }
}

fn read_one_async(fd: i32) -> i32 {
    var b: [u8; 1] = [0u8];
    loop {
        var n: i64 = -1i64;
        unsafe { n = read(fd, b[0].~&, 1usize); }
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
        unsafe { n = write(fd, chunk[0].^&, usize(rem)); }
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
        unsafe { n = read(fd, buf[0].~&, 4096usize); }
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
    unsafe { write(wfd, wb[0].^&, 1usize); }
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
            unsafe { prc = pipe(fds[0].~&); }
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
            match tasks.pop() {
                Option.Some(t) => {
                    let v = t.wait();
                    if v < 0 {
                        ok = false;
                    } else {
                        sum += i64(v);
                    }
                }
                Option.None() => { break; }
            }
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
    unsafe { prc = pipe(fds[0].~&); }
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
    unsafe { prc = pipe(fds[0].~&); }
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
    unsafe { write(wfd, wb[0].^&, 1usize); }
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
    unsafe { prc = pipe(fds[0].~&); }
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
        match t.cancel() {
            Option.None() => { cancelled_none = true; }
            Option.Some(_) => { cancelled_none = false; }
        }
    }
    // Write after cancel to ensure no dangling frame pointer in reactor.
    var wb: [u8; 1] = [9u8];
    unsafe { write(wfd, wb[0].^&, 1usize); }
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
        unsafe { prc1 = pipe(fds1[0].~&); }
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
        unsafe { write(w1, b1[0].^&, 1usize); }
        let _ = read_one_async(r1);
        unsafe { write(w1, b1[0].^&, 1usize); }
        // Close r1 BEFORE draining the newly written byte (so epoll edge may be in flight).
        close_fd(r1);
        close_fd(w1);

        // Immediately open a fresh pipe (OS typically reuses r1's fd integer).
        var fds2: [i32; 2] = [-1, -1];
        var prc2: i32 = -1;
        unsafe { prc2 = pipe(fds2[0].~&); }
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
    }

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
struct Guard {
    id: i32;
}
impl SyncOnly for Guard {}
fn bad(fd: i64) -> i32 {
    let g = Guard { id: 1 };
    let ev = async_io_wait(fd, 1);
    return ev + g.id;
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
    }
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
    for forbidden in ["@epoll_create1", "@epoll_ctl", "@epoll_wait", "@eventfd"] {
        assert!(
            !win_ir.contains(forbidden),
            "Win64 io reactor IR must not contain Linux symbol {forbidden}"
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
