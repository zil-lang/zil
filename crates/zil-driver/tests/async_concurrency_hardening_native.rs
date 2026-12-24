//! High-contention concurrency safety tests for the M:N work-stealing stackless
//! async runtime:
//! - 4P4C / 8P8C bounded channels (`cap = 1, 3, 16`), mid-flight `close`, and
//!   non-`Copy` `Drop` payloads + unawaited scope-slab `Drop` cleanup.
//! - Same-thread `!Send` pinned tasks communicating via `Chan<T>`.
//! - High-frequency `select` cancellation + 16-shard timer disarm/remove races,
//!   `Signal` lost-wakeup boundary, `Mutex<T>`, `Limit`, and work-stealing trees.
//! - Real Clang ASAN/LSAN and TSAN instrumentation of emitted LLVM IR on Linux
//!   when the host clang sanitizer runtimes are installed.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::ResultCategory;
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-async-harden-{name}-{}", std::process::id()));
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
            "{label} ({cfg_label}) failed to build: {:?}",
            report.diagnostics
        );
        let output = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("execute binary");
        assert_eq!(
            output.status.code(),
            Some(expected_exit),
            "{label} ({cfg_label}) exited with {:?}, expected {expected_exit}\nstdout: {}\nstderr: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

const CHAN_MPMC_CLOSE_DROP_AND_PINNED_SRC: &str = r#"
import std.task;

struct DropItem<@c> {
    drops: AtomicI64^c,
    val: i64,
}

impl<@c> Drop for DropItem<@c> {
    fn drop(self~) {
        let _ = atomic_fetch_add_ordered(self.drops, 1i64, MemoryOrder.AcqRel);
    }
}

fn prod_i64(ch: task.Chan<i64>^, start: i64, count: i64) -> i64 {
    var i: i64 = 0i64;
    var sum: i64 = 0i64;
    while i < count {
        let v = start + i;
        if !ch.send(v) { return -1i64; }
        sum += v;
        i += 1i64;
    }
    return sum;
}

fn cons_i64(ch: task.Chan<i64>^) -> i64 {
    var sum: i64 = 0i64;
    loop {
        ch.recv() match {
            Option.Some(v) => { sum += v; }
            Option.None() => { break; }
        };
    }
    return sum;
}

fn run_mpmc(np: i64, nc: i64, cap: i64, per_p: i64) -> bool {
    let ch = task.Chan::<i64>.new(cap);
    var sent: i64 = 0i64;
    var recvd: i64 = 0i64;
    grp: {
        var consumers: Vec<Task<@grp, i64>> = Vec.new();
        var c: i64 = 0i64;
        while c < nc {
            consumers.push(go@grp cons_i64(ch^));
            c += 1i64;
        }
        pgrp: {
            var producers: Vec<Task<@pgrp, i64>> = Vec.new();
            var p: i64 = 0i64;
            while p < np {
                producers.push(go@pgrp prod_i64(ch^, p * per_p + 1i64, per_p));
                p += 1i64;
            }
            loop {
                producers.pop() match {
                    Option.Some(t) => {
                        let s = t.wait();
                        if s < 0i64 { return false; }
                        sent += s;
                    }
                    Option.None() => { break; }
                };
            }
        }
        ch.close();
        loop {
            consumers.pop() match {
                Option.Some(t) => { recvd += t.wait(); }
                Option.None() => { break; }
            };
        }
    }
    let total_n = np * per_p;
    let expected = total_n * (total_n + 1i64) / 2i64;
    return sent == expected && recvd == expected && ch.is_closed() && ch.len() == 0i64;
}

fn close_prod(ch: task.Chan<i64>^, sent_sum: AtomicI64^, base: i64) {
    var i: i64 = 0i64;
    while i < 1000i64 {
        let v = base + i + 1i64;
        if ch.send(v) {
            let _ = atomic_fetch_add_ordered(sent_sum, v, MemoryOrder.AcqRel);
        } else {
            return;
        }
        i += 1i64;
    }
}

fn close_cons(ch: task.Chan<i64>^, recv_sum: AtomicI64^) {
    loop {
        ch.recv() match {
            Option.Some(v) => {
                let _ = atomic_fetch_add_ordered(recv_sum, v, MemoryOrder.AcqRel);
            }
            Option.None() => { return; }
        };
    }
}

fn run_drop_chan<@c>(drops: AtomicI64^c) -> bool {
    let ch = task.Chan::<DropItem<@c>>.new(3i64);
    var i: i64 = 0i64;
    while i < 3i64 {
        if !ch.send(DropItem { drops: drops, val: i }) { return false; }
        i += 1i64;
    }
    ch.recv() match {
        Option.Some(it) => { if it.val != 0i64 { return false; } }
        Option.None() => { return false; }
    };
    return ch.len() == 2i64;
}

fn make_unawaited_drop<@c>(drops: AtomicI64^c, v: i64) -> DropItem<@c> {
    return DropItem { drops: drops, val: v };
}

fn pinned_sender(cell: Cell<i64>^, ch: task.Chan<i64>^, n: i64) -> i64 {
    var i: i64 = 0i64;
    while i < n {
        let cur = cell.get();
        cell.set(cur + 1i64);
        if !ch.send(i + 1i64) { return -1i64; }
        i += 1i64;
    }
    ch.close();
    return cell.get();
}

fn pinned_receiver(cell: Cell<i64>^, ch: task.Chan<i64>^) -> i64 {
    var sum: i64 = 0i64;
    loop {
        ch.recv() match {
            Option.Some(v) => {
                sum += v;
                let cur = cell.get();
                cell.set(cur + 1i64);
            }
            Option.None() => { break; }
        };
    }
    return sum;
}

fn main() -> i32 {
    if !run_mpmc(4i64, 4i64, 1i64, 500i64) { return 1; }
    if !run_mpmc(4i64, 4i64, 3i64, 1000i64) { return 2; }
    if !run_mpmc(8i64, 8i64, 16i64, 1000i64) { return 3; }

    let ch_c = task.Chan::<i64>.new(3i64);
    let ssum = AtomicI64.new(0i64);
    let rsum = AtomicI64.new(0i64);
    cgrp: {
        var i: i64 = 0i64;
        while i < 8i64 {
            let _p = go@cgrp close_prod(ch_c^, ssum^, i * 10000i64);
            let _c = go@cgrp close_cons(ch_c^, rsum^);
            i += 1i64;
        }
        task.sleep_ms(1u64);
        ch_c.close();
    }
    if atomic_load_ordered(ssum^, MemoryOrder.Acquire) != atomic_load_ordered(rsum^, MemoryOrder.Acquire) {
        return 4;
    }

    let drops = AtomicI64.new(0i64);
    if !run_drop_chan(drops^) { return 5; }
    if atomic_load_ordered(drops^, MemoryOrder.Acquire) != 3i64 { return 6; }

    slab_grp: {
        var k: i64 = 0i64;
        while k < 320i64 {
            let _u = go@slab_grp make_unawaited_drop(drops^, k);
            k += 1i64;
        }
    }
    if atomic_load_ordered(drops^, MemoryOrder.Acquire) != 323i64 { return 7; }

    let local_cell = Cell.new(0i64);
    let p_ch = task.Chan::<i64>.new(3i64);
    var p_sum: i64 = 0i64;
    p_blk: {
        let ts = go@p_blk pinned_sender(local_cell^, p_ch^, 200i64);
        let tr = go@p_blk pinned_receiver(local_cell^, p_ch^);
        let _ = ts.wait();
        p_sum = tr.wait();
    }
    if p_sum != 20100i64 { return 8; }
    if local_cell.get() != 400i64 { return 9; }

    return 0;
}
"#;

const SELECT_TIMER_MUTEX_LIMIT_STEAL_SRC: &str = r#"
import std.task;

fn mutex_worker(m: task.Mutex<i64>^, iters: i64) {
    var i: i64 = 0i64;
    while i < iters {
        lk: {
            var g = m.lock();
            let v = g.get().*;
            g.get_mut().* = v + 1i64;
        }
        i += 1i64;
    }
}

fn limit_worker(lim: task.Limit^, active: AtomicI64^, peak: AtomicI64^, done: AtomicI64^) {
    var i: i64 = 0i64;
    while i < 25i64 {
        tk: {
            let _p = lim.take();
            let cur = atomic_fetch_add_ordered(active, 1i64, MemoryOrder.AcqRel) + 1i64;
            let prev = atomic_load_ordered(peak, MemoryOrder.Acquire);
            if cur > prev {
                let _ = atomic_compare_exchange_ordered(peak, prev, cur, MemoryOrder.AcqRel, MemoryOrder.Acquire);
            }
            yield_now();
            let _ = atomic_fetch_add_ordered(active, -1i64, MemoryOrder.AcqRel);
        }
        let _ = atomic_fetch_add_ordered(done, 1i64, MemoryOrder.AcqRel);
        i += 1i64;
    }
}

fn signal_waiter(sig: task.Signal^, woke: AtomicI64^) {
    sig.wait();
    let _ = atomic_fetch_add_ordered(woke, 1i64, MemoryOrder.AcqRel);
}

fn inline_child(x: i64) -> i64 {
    yield_now();
    return x * 2i64 + 1i64;
}

fn nested_steal_worker(depth: i64, x: i64) -> i64 {
    if depth <= 0i64 {
        return inline_child(x);
    }
    var sum: i64 = 0i64;
    g: {
        let a = go@g nested_steal_worker(depth - 1i64, x);
        let b = go@g nested_steal_worker(depth - 1i64, x + 1i64);
        sum = a.wait() + b.wait();
    }
    return sum;
}

fn timer_race_worker(sig: task.Signal^, ch: task.Chan<i64>^, ms: u64, cleaned: AtomicI64^) -> i64 {
    defer {
        let _ = atomic_fetch_add_ordered(cleaned, 1i64, MemoryOrder.AcqRel);
    }
    return select {
        _ = sig.wait() => 1i64,
        _ = ch.recv() => 2i64,
        _ = task.sleep_ms(ms) => 3i64,
    };
}

fn main() -> i32 {
    let mtx = task.Mutex::<i64>.new(0i64);
    m_grp: {
        var i: i64 = 0i64;
        while i < 8i64 {
            let _ = go@m_grp mutex_worker(mtx^, 250i64);
            i += 1i64;
        }
    }
    chk: {
        let g = mtx.lock();
        if g.get().* != 2000i64 { return 1; }
    }

    let lim = task.Limit.new(3i64);
    let active = AtomicI64.new(0i64);
    let peak = AtomicI64.new(0i64);
    let done = AtomicI64.new(0i64);
    l_grp: {
        var i: i64 = 0i64;
        while i < 16i64 {
            let _ = go@l_grp limit_worker(lim^, active^, peak^, done^);
            i += 1i64;
        }
    }
    if atomic_load_ordered(done^, MemoryOrder.Acquire) != 400i64 { return 2; }
    if atomic_load_ordered(peak^, MemoryOrder.Acquire) > 3i64 { return 3; }

    var round: i64 = 0i64;
    while round < 40i64 {
        let sig = task.Signal.new();
        let woke = AtomicI64.new(0i64);
        w_grp: {
            var j: i64 = 0i64;
            while j < 8i64 {
                let _ = go@w_grp signal_waiter(sig^, woke^);
                j += 1i64;
            }
            if round % 2i64 == 0i64 {
                yield_now();
            }
            sig.fire();
        }
        if atomic_load_ordered(woke^, MemoryOrder.Acquire) != 8i64 { return 4; }
        round += 1i64;
    }

    let tree_res = nested_steal_worker(9i64, 1i64);
    if tree_res <= 0i64 { return 5; }

    let r_sig = task.Signal.new();
    let r_ch = task.Chan::<i64>.new(8i64);
    let r_clean = AtomicI64.new(0i64);
    r_grp: {
        var handles: Vec<Task<@r_grp, i64>> = Vec.new();
        var k: i64 = 0i64;
        while k < 300i64 {
            let ms = u64(k % 3i64);
            handles.push(go@r_grp timer_race_worker(r_sig^, r_ch^, ms, r_clean^));
            k += 1i64;
        }
        var m: i64 = 0i64;
        while m < 10i64 {
            let _ = r_ch.try_send(m);
            m += 1i64;
        }
        task.sleep_ms(1u64);
        r_sig.fire();
        loop {
            handles.pop() match {
                Option.Some(t) => { let _ = t.cancel(); }
                Option.None() => { break; }
            };
        }
    }
    if atomic_load_ordered(r_clean^, MemoryOrder.Acquire) != 300i64 { return 6; }

    return 0;
}
"#;

#[test]
fn chan_mpmc_close_drop_and_pinned_tasks_native() {
    let dir = temp_dir("mpmc-drop-pinned");
    run_dual_native(
        &dir,
        "mpmc_drop_pinned",
        CHAN_MPMC_CLOSE_DROP_AND_PINNED_SRC,
        0,
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn select_timer_shard_mutex_limit_and_work_steal_native() {
    let dir = temp_dir("select-timer-steal");
    run_dual_native(
        &dir,
        "select_timer_steal",
        SELECT_TIMER_MUTEX_LIMIT_STEAL_SRC,
        0,
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
fn clang_supports_sanitizer(dir: &Path, flag: &str) -> bool {
    let probe_c = dir.join("san_probe.c");
    let probe_bin = dir.join("san_probe");
    if std::fs::write(&probe_c, "int main(void) { return 0; }\n").is_err() {
        return false;
    }
    let ok = Command::new("clang")
        .args(["-O1", flag])
        .arg(&probe_c)
        .arg("-o")
        .arg(&probe_bin)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let _ = std::fs::remove_file(&probe_c);
    let _ = std::fs::remove_file(&probe_bin);
    ok
}

#[cfg(target_os = "linux")]
fn annotate_llvm_ir_for_sanitizer(ir: &str, attr: &str) -> String {
    let mut out = String::with_capacity(ir.len() + 8192);
    for line in ir.lines() {
        if line.starts_with("define ") && line.ends_with('{') {
            let prefix = &line[..line.len() - 1];
            out.push_str(prefix);
            out.push(' ');
            out.push_str(attr);
            out.push_str(" {\n");
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

#[cfg(target_os = "linux")]
fn run_sanitizer_suite_on_src(dir: &Path, label: &str, src: &str) {
    let entry = dir.join(format!("{label}.zil"));
    std::fs::write(&entry, src).expect("write source");
    let exe = dir.join(format!("{label}_base"));
    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Build,
        optimization: Optimization::O2,
        backend: NativeBackend::Clang,
        output: Some(exe),
        codegen: CodegenOptions { units: 1, jobs: 1 },
        ..CompileOptions::default()
    };
    let report = session.compile_path(&entry, &opts);
    assert_eq!(
        report.status,
        ResultCategory::Success,
        "{label} failed to build for sanitizer: {:?}",
        report.diagnostics
    );
    let ll_path = report
        .artifacts
        .get("llvm")
        .expect("emitted llvm artifact path");
    let ir = std::fs::read_to_string(ll_path).expect("read emitted llvm ir");

    let sanitizers = [
        (
            "asan",
            "sanitize_address",
            "-fsanitize=address",
            "ASAN_OPTIONS",
            "detect_leaks=1:halt_on_error=1",
        ),
        (
            "tsan",
            "sanitize_thread",
            "-fsanitize=thread",
            "TSAN_OPTIONS",
            "halt_on_error=1:second_deadlock_stack=1",
        ),
    ];

    let mut skipped = Vec::new();
    for (san_name, ir_attr, flag, env_key, env_val) in sanitizers {
        if !clang_supports_sanitizer(dir, flag) {
            skipped.push(san_name);
            continue;
        }
        let patched = annotate_llvm_ir_for_sanitizer(&ir, ir_attr);
        let san_ll = dir.join(format!("{label}_{san_name}.ll"));
        let san_bin = dir.join(format!("{label}_{san_name}"));
        std::fs::write(&san_ll, patched).expect("write sanitized ir");
        let compile = Command::new("clang")
            .args(["-O1", "-g", flag, "-Wno-override-module"])
            .arg(&san_ll)
            .arg("-o")
            .arg(&san_bin)
            .args(["-lpthread", "-lm"])
            .output()
            .expect("invoke clang with sanitizer");
        assert!(
            compile.status.success(),
            "clang {flag} failed for {label}:\n{}",
            String::from_utf8_lossy(&compile.stderr)
        );
        let run = Command::new(&san_bin)
            .env(env_key, env_val)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run sanitized binary");
        assert_eq!(
            run.status.code(),
            Some(0),
            "{label} ({san_name}) failed with {:?}\nstdout: {}\nstderr: {}",
            run.status.code(),
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
        assert!(
            run.stderr.is_empty(),
            "{label} ({san_name}) reported warnings:\n{}",
            String::from_utf8_lossy(&run.stderr)
        );
    }
    assert!(
        skipped.is_empty(),
        "expected clang to support and run BOTH ASAN and TSAN on Linux test host for {label}, skipped: {skipped:?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_asan_lsan_and_tsan_async_concurrency_clean() {
    let dir = temp_dir("linux-sanitizers");
    run_sanitizer_suite_on_src(
        &dir,
        "mpmc_drop_pinned",
        CHAN_MPMC_CLOSE_DROP_AND_PINNED_SRC,
    );
    run_sanitizer_suite_on_src(
        &dir,
        "select_timer_steal",
        SELECT_TIMER_MUTEX_LIMIT_STEAL_SRC,
    );
    let _ = std::fs::remove_dir_all(&dir);
}
