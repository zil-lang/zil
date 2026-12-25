//! Dual-backend native acceptance, 10,000-task concurrency, bounded OS thread,
//! lost-wakeup stress, cancel-race / `select` loser quiescence, pinned `!Send`,
//! reusable bounded `blocking(f)` pool, and zero-busy-wait IR audit tests for
//! the wake-driven M:N fixed-thread-pool stackless coroutine executor.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::ResultCategory;
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-async-mn-{name}-{}", std::process::id()));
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

/// Linux helper snippet that parses `Threads:\t<N>` from `/proc/self/status`.
/// On non-Linux hosts returns a fixed bounded sentinel `4`.
fn thread_count_helper_zil() -> &'static str {
    if cfg!(target_os = "linux") {
        r#"
import std.fs;

fn current_os_threads() -> i64 {
    fs.read_to_bytes("/proc/self/status") match {
        .ok(bytes) => {
            let n = bytes.len();
            var i: i64 = 0i64;
            // Search for "Threads:" (84,104,114,101,97,100,115,58)
            while i + 9i64 < n {
                if bytes[i] == 84u8 &&
                    bytes[i + 1i64] == 104u8 &&
                    bytes[i + 2i64] == 114u8 &&
                    bytes[i + 3i64] == 101u8 &&
                    bytes[i + 4i64] == 97u8 &&
                    bytes[i + 5i64] == 100u8 &&
                    bytes[i + 6i64] == 115u8 &&
                    bytes[i + 7i64] == 58u8
                {
                    var j = i + 8i64;
                    while j < n && (bytes[j] == 9u8 || bytes[j] == 32u8) {
                        j += 1i64;
                    }
                    var acc: i64 = 0i64;
                    while j < n && bytes[j] >= 48u8 && bytes[j] <= 57u8 {
                        acc = acc * 10i64 + i64(bytes[j] - 48u8);
                        j += 1i64;
                    }
                    return acc;
                }
                i += 1i64;
            }
            return -1i64;
        }
        .err(_) => { return -2i64; }
    };
}
"#
    } else {
        r#"
fn current_os_threads() -> i64 {
    return 4i64;
}
"#
    }
}

#[test]
fn ten_thousand_concurrent_tasks_with_bounded_os_threads_native() {
    let dir = temp_dir("10k_tasks");
    let helper = thread_count_helper_zil();
    let src = format!(
        r#"
import std.task;
{helper}

fn worker_sig(sig: task.Signal^, done: AtomicI64^, id: i64) -> i64 {{
    sig.wait();
    let _ = atomic_fetch_add_ordered(done, 1i64, MemoryOrder.AcqRel);
    return id + 1i64;
}}

fn worker_send(ch: task.Chan<i64>^, done: AtomicI64^, id: i64) -> i64 {{
    let ok = ch.send(id + 1i64);
    let _ = atomic_fetch_add_ordered(done, 1i64, MemoryOrder.AcqRel);
    if ok {{ return 0i64; }}
    return -1000000i64;
}}

fn worker_recv(ch: task.Chan<i64>^, done: AtomicI64^, id: i64) -> i64 {{
    var v: i64 = -1000000i64;
    ch.recv() match {{
        Option.Some(n) => {{ v = n; }}
        Option.None() => {{ v = -1000000i64; }}
    }};
    let _ = atomic_fetch_add_ordered(done, 1i64, MemoryOrder.AcqRel);
    return v + (id + 1i64);
}}

fn worker_sel(never: task.Signal^, done: AtomicI64^, id: i64) -> i64 {{
    let won = select {{
        _ = task.sleep_ms(1u64) => 1i64,
        _ = never.wait() => -1000000i64,
    }};
    let _ = atomic_fetch_add_ordered(done, 1i64, MemoryOrder.AcqRel);
    if won == 1i64 {{ return id + 1i64; }}
    return won;
}}

fn worker_lim(lim: task.Limit^, done: AtomicI64^, id: i64) -> i64 {{
    let _p = lim.take();
    let _ = atomic_fetch_add_ordered(done, 1i64, MemoryOrder.AcqRel);
    return id + 1i64;
}}

fn main() -> i32 {{
    let sig = task.Signal.new();
    let never = task.Signal.new();
    let ch = task.Chan::<i64>.new(64i64);
    let lim = task.Limit.new(32i64);
    let done_count = AtomicI64.new(0i64);

    var total: i64 = 0i64;
    var threads_mid: i64 = 0i64;

    batch: {{
        var tasks: Vec<Task<@batch, i64>> = Vec.new();

        // 0..2000: wait on Signal
        var i: i64 = 0i64;
        while i < 2000i64 {{
            tasks.push(go@batch worker_sig(sig^, done_count^, i));
            i += 1i64;
        }}

        // 2000..4000: send into bounded Chan<i64> (backpressure)
        while i < 4000i64 {{
            tasks.push(go@batch worker_send(ch^, done_count^, i));
            i += 1i64;
        }}

        // 4000..6000: receive from bounded Chan<i64>
        while i < 6000i64 {{
            tasks.push(go@batch worker_recv(ch^, done_count^, i));
            i += 1i64;
        }}

        // 6000..8000: select racing sleep_ms(1) against an unfired Signal
        while i < 8000i64 {{
            tasks.push(go@batch worker_sel(never^, done_count^, i));
            i += 1i64;
        }}

        // 8000..10000: contend on Limit(32)
        while i < 10000i64 {{
            tasks.push(go@batch worker_lim(lim^, done_count^, i));
            i += 1i64;
        }}

        // Snapshot OS thread count while all 10,000 tasks are live.
        threads_mid = current_os_threads();
        sig.fire();

        loop {{
            tasks.pop() match {{
                Option.Some(t) => {{
                    total += t.wait();
                }}
                Option.None() => {{ break; }}
            }}
        }}
    }}

    let threads_end = current_os_threads();
    let completed = atomic_load_ordered(done_count^, MemoryOrder.Acquire);
    // Expected sum: 1 + 2 + ... + 10000 = 10000 * 10001 / 2 = 50005000
    if completed != 10000i64 {{ return 10; }}
    if total != 50005000i64 {{ return 11; }}
    if threads_mid < 2i64 || threads_mid > 32i64 {{ return 12; }}
    if threads_end < 2i64 || threads_end > 32i64 {{ return 13; }}
    if lim.available() != 32i64 {{ return 14; }}
    return 0;
}}
"#
    );
    run_dual_native(&dir, "ten_thousand_tasks", &src, 0);
}

#[test]
fn zero_busy_wait_ir_and_stdlib_audit() {
    // 1. Audit `lib/std/task.zil`: zero `yield_now` busy-wait polling loops.
    let std_task = include_str!("../../../lib/std/task.zil");
    assert!(
        !std_task.contains("yield_now"),
        "lib/std/task.zil must not contain yield_now polling loops"
    );

    // 2. Audit emitted Linux x86_64 and Windows x64 IR + structured IR parsing.
    let src = r#"
import std.task;

fn unwrap_or(x: Option<i32>, fallback: i32) -> i32 {
    x match {
        Option.Some(n) => { return n; }
        Option.None() => { return fallback; }
    };
}

fn main() -> i32 {
    let sig = task.Signal.new();
    let lim = task.Limit.new(2i64);
    let ch = task.Chan::<i32>.new(2i64);
    let mu = task.Mutex::<i32>.new(1);
    let t = go {
        let _p = lim.take();
        let g = mu.lock();
        let v = g.get().*;
        let _ = ch.send(v + 6);
        sig.fire();
    };
    sig.wait();
    task.sleep_ms(1u64);
    let chosen = select {
        x = ch.recv() => unwrap_or(x, 0),
        _ = task.sleep_ms(10u64) => -1,
    };
    t.wait();
    let b = blocking(() -> i32 => 3);
    return chosen + b - 10;
}
"#;
    let linux_time = include_str!("../../../lib/std/time.zil");
    let linux_lowered = zil_typeck::lower_sources(
        &[
            ("std.time", linux_time),
            ("std.task", std_task),
            ("main", src),
        ],
        None,
    )
    .unwrap_or_else(|d| panic!("lower linux std.task failed: {d:?}"));
    let linux_cert =
        zil_solve::solve_module(&linux_lowered.module, zil_solve::Budget { steps: 500_000 })
            .expect("linux solves");
    let linux_verified = zil_check::check_module(
        linux_lowered.module,
        &linux_cert,
        zil_check::CheckBudget { steps: 500_000 },
    )
    .expect("linux checks");
    let linux_triple = "x86_64-unknown-linux-gnu";
    let linux_ir =
        zil_backend_llvm::emit_verified_body_for_target(&linux_verified, true, linux_triple)
            .expect("emit linux IR");
    zil_backend_llvm::build_structured_module(&linux_ir, linux_triple, "linux-mn-audit")
        .unwrap_or_else(|e| panic!("linux build_structured_module failed: {e:?}"));

    assert!(
        !linux_ir.contains("@sched_yield"),
        "Linux async runtime IR must not emit @sched_yield busy-wait calls"
    );
    for sym in [
        "@__zil_async_pool_worker",
        "@__zil_async_park_i32",
        "@__zil_async_park_i64",
        "@__zil_async_sleep_arm",
        "@__zil_async_blocking_worker",
        "@pthread_cond_timedwait",
    ] {
        assert!(
            linux_ir.contains(sym),
            "expected Linux M:N executor symbol `{sym}` in emitted IR"
        );
    }

    let win_time = include_str!("../../../lib/std/windows/time.zil");
    let win_lowered = zil_typeck::lower_sources(
        &[
            ("std.time", win_time),
            ("std.task", std_task),
            ("main", src),
        ],
        None,
    )
    .unwrap_or_else(|d| panic!("lower win64 std.task failed: {d:?}"));
    let win_cert =
        zil_solve::solve_module(&win_lowered.module, zil_solve::Budget { steps: 500_000 })
            .expect("win64 solves");
    let win_verified = zil_check::check_module(
        win_lowered.module,
        &win_cert,
        zil_check::CheckBudget { steps: 500_000 },
    )
    .expect("win64 checks");
    let win_triple = zil_base::TargetProfile::windows_x64_llvm().triple;
    let win_ir = zil_backend_llvm::emit_verified_body_for_target(&win_verified, true, &win_triple)
        .expect("emit win64 IR");
    zil_backend_llvm::build_structured_module(&win_ir, &win_triple, "win64-mn-audit")
        .unwrap_or_else(|e| panic!("win64 build_structured_module failed: {e:?}"));

    assert!(
        !win_ir.contains("call void @Sleep(i32 0)"),
        "Windows async runtime IR must not emit Sleep(0) busy-wait calls"
    );
    for sym in [
        "@InitializeSRWLock",
        "@InitializeConditionVariable",
        "@SleepConditionVariableSRW",
        "@WakeConditionVariable",
        "@WakeAllConditionVariable",
        "@QueryPerformanceCounter",
        "@GetSystemInfo",
        "@_beginthreadex",
    ] {
        assert!(
            win_ir.contains(sym),
            "expected Win64 M:N executor symbol `{sym}` in emitted IR"
        );
    }
}

#[test]
fn lost_wakeup_stress_signal_limit_chan_mutex_native() {
    let dir = temp_dir("lost_wakeup_stress");
    let src = r#"
import std.task;

fn send_one(ch: task.Chan<i64>^, val: i64) {
    let _ = ch.send(val);
}

fn recv_into_sum(ch: task.Chan<i64>^, sum: AtomicI64^) {
    ch.recv() match {
        Option.Some(v) => {
            let _ = atomic_fetch_add_ordered(sum, v, MemoryOrder.AcqRel);
        }
        Option.None() => {}
    };
}

fn main() -> i32 {
    // 1. Signal broadcast stress: 80 rounds of 1 firer racing 4 concurrent waiters.
    var r: i64 = 0i64;
    while r < 80i64 {
        let sig = task.Signal.new();
        let hits = AtomicI32.new(0);
        round_blk: {
            let w1 = go@round_blk { sig.wait(); let _ = atomic_fetch_add_ordered(hits^, 1, MemoryOrder.AcqRel); };
            let w2 = go@round_blk { sig.wait(); let _ = atomic_fetch_add_ordered(hits^, 1, MemoryOrder.AcqRel); };
            let w3 = go@round_blk { sig.wait(); let _ = atomic_fetch_add_ordered(hits^, 1, MemoryOrder.AcqRel); };
            let w4 = go@round_blk { sig.wait(); let _ = atomic_fetch_add_ordered(hits^, 1, MemoryOrder.AcqRel); };
            let f = go@round_blk { sig.fire(); };
            f.wait();
            w1.wait();
            w2.wait();
            w3.wait();
            w4.wait();
        }
        if atomic_load_ordered(hits^, MemoryOrder.Acquire) != 4 {
            return 1;
        }
        r += 1i64;
    }

    // 2. Limit(3) stress across 200 concurrent tasks: verify concurrency bound <= 3.
    let lim = task.Limit.new(3i64);
    let in_flight = AtomicI64.new(0i64);
    let over_limit = AtomicI32.new(0);
    let lim_done = AtomicI64.new(0i64);
    lim_blk: {
        var i: i64 = 0i64;
        while i < 200i64 {
            let _t = go@lim_blk {
                let _p = lim.take();
                let cur = atomic_fetch_add_ordered(in_flight^, 1i64, MemoryOrder.AcqRel) + 1i64;
                if cur > 3i64 {
                    atomic_store_ordered(over_limit^, 1, MemoryOrder.Release);
                }
                yield_now();
                let _ = atomic_fetch_add_ordered(in_flight^, -1i64, MemoryOrder.AcqRel);
                let _ = atomic_fetch_add_ordered(lim_done^, 1i64, MemoryOrder.AcqRel);
            };
            i += 1i64;
        }
    }
    if atomic_load_ordered(over_limit^, MemoryOrder.Acquire) != 0 { return 2; }
    if atomic_load_ordered(lim_done^, MemoryOrder.Acquire) != 200i64 { return 3; }
    if lim.available() != 3i64 { return 4; }

    // 3. Chan(2) heavy MPMC backpressure: 100 producers x 100 consumers.
    let ch = task.Chan::<i64>.new(2i64);
    let sum = AtomicI64.new(0i64);
    chan_blk: {
        var p: i64 = 0i64;
        while p < 100i64 {
            let _tp = go@chan_blk send_one(ch^, p + 1i64);
            let _tc = go@chan_blk recv_into_sum(ch^, sum^);
            p += 1i64;
        }
    }
    if atomic_load_ordered(sum^, MemoryOrder.Acquire) != 5050i64 { return 5; }

    // 4. task.Mutex<i64> contended across 100 tasks x 5 increments with suspend inside guard.
    let mu = task.Mutex::<i64>.new(0i64);
    mu_blk: {
        var m: i64 = 0i64;
        while m < 100i64 {
            let _tm = go@mu_blk {
                var k: i64 = 0i64;
                while k < 5i64 {
                    var g = mu.lock();
                    let cur = rd: { g.get().* };
                    yield_now();
                    g.get_mut().* = cur + 1i64;
                    k += 1i64;
                }
            };
            m += 1i64;
        }
    }
    let final_g = mu.lock();
    if final_g.get().* != 500i64 { return 6; }
    return 0;
}
"#;
    run_dual_native(&dir, "lost_wakeup_stress", src, 0);
}

#[test]
fn suspend_cancel_race_and_select_loser_quiescence_stress_native() {
    let dir = temp_dir("cancel_race_select");
    let src = r#"
import std.task;

fn release_val<T>(_v: T) {}

fn unwrap_or(x: Option<i32>, fallback: i32) -> i32 {
    x match {
        Option.Some(n) => { return n; }
        Option.None() => { return fallback; }
    };
}

fn main() -> i32 {
    let cleanup_hits = AtomicI32.new(0);

    // 1. 80 rounds of select racing sleep_ms(50) against immediate Chan.recv (timer disarm on cancel).
    var r: i64 = 0i64;
    while r < 80i64 {
        let ch = task.Chan::<i32>.new(1i64);
        let winner = AtomicI32.new(0);
        race_blk: {
            let _sender = go@race_blk {
                let _ = ch.send(42);
            };
            let res = select {
                v = ch.recv() => unwrap_or(v, -1),
                _ = task.sleep_ms(50u64) => -2,
            };
            atomic_store_ordered(winner^, res, MemoryOrder.Release);
        }
        if atomic_load_ordered(winner^, MemoryOrder.Acquire) != 42 {
            return 1;
        }
        r += 1i64;
    }

    // 2. Cancel tasks parked on sleep_ms(500), Signal, Limit, Chan, and Mutex;
    //    verify defer runs cleanly AND uncancelled sibling waiters still receive baton-passed wakeups.
    let never_sig = task.Signal.new();
    let lim = task.Limit.new(1i64);
    let ch_empty = task.Chan::<i32>.new(1i64);
    let mu = task.Mutex::<i32>.new(0);

    let hold_p = lim.take();
    let hold_g = mu.lock();

    let t_sleep = go {
        defer { let _ = atomic_fetch_add_ordered(cleanup_hits^, 1, MemoryOrder.AcqRel); }
        task.sleep_ms(500u64);
    };
    let t_sig = go {
        defer { let _ = atomic_fetch_add_ordered(cleanup_hits^, 1, MemoryOrder.AcqRel); }
        never_sig.wait();
    };
    let t_lim_canc = go {
        defer { let _ = atomic_fetch_add_ordered(cleanup_hits^, 1, MemoryOrder.AcqRel); }
        let _p = lim.take();
    };
    let t_lim_live = go {
        let _p = lim.take();
        77
    };
    let t_ch_canc = go {
        defer { let _ = atomic_fetch_add_ordered(cleanup_hits^, 1, MemoryOrder.AcqRel); }
        let _ = ch_empty.recv();
    };
    let t_ch_live = go {
        unwrap_or(ch_empty.recv(), -1)
    };
    let t_mu_canc = go {
        defer { let _ = atomic_fetch_add_ordered(cleanup_hits^, 1, MemoryOrder.AcqRel); }
        let _g = mu.lock();
    };
    let t_mu_live = go {
        let g = mu.lock();
        g.get().* + 88
    };

    // Let waiters park, then cancel the cancelled subset while releasing resources concurrently.
    task.sleep_ms(2u64);
    let _ = t_sleep.cancel();
    let _ = t_sig.cancel();
    let _ = t_lim_canc.cancel();
    let _ = t_ch_canc.cancel();
    let _ = t_mu_canc.cancel();

    release_val(hold_p);
    let _ = ch_empty.send(99);
    release_val(hold_g);

    if t_lim_live.wait() != 77 { return 2; }
    if t_ch_live.wait() != 99 { return 3; }
    if t_mu_live.wait() != 88 { return 4; }
    if atomic_load_ordered(cleanup_hits^, MemoryOrder.Acquire) != 5 { return 5; }
    return 0;
}
"#;
    run_dual_native(&dir, "cancel_race_select", src, 0);
}

#[test]
fn pinned_not_send_task_with_timers_and_channel_native() {
    let dir = temp_dir("pinned_timer_chan");
    let src = r#"
import std.task;

fn main() -> i32 {
    let local_cell = Cell.new(10);
    let sig = task.Signal.new();
    let ch = task.Chan::<i32>.new(2i64);

    // Movable worker fires Signal and sends into Chan after a short timer sleep.
    let producer = go {
        task.sleep_ms(2u64);
        let _ = ch.send(32);
        sig.fire();
    };

    // Auto-pinned (!Send because it captures `local_cell^`) wakes on Signal + Chan + sleep_ms.
    let pinned = go {
        sig.wait();
        var got: i32 = 0;
        ch.recv() match {
            Option.Some(v) => { got = v; }
            Option.None() => { got = -1; }
        };
        task.sleep_ms(1u64);
        let prev = local_cell.get();
        local_cell.set(prev + got);
        local_cell.get()
    };

    let res = pinned.wait();
    producer.wait();
    if res != 42 { return 1; }
    if local_cell.get() != 42 { return 2; }
    return 0;
}
"#;
    run_dual_native(&dir, "pinned_timer_chan", src, 0);
}

#[test]
fn reusable_bounded_blocking_pool_stress_native() {
    let dir = temp_dir("blocking_pool_stress");
    let helper = thread_count_helper_zil();
    let src = format!(
        r#"
import std.task;
{helper}

fn blocking_batch(total: AtomicI64^, base: i64) {{
    var k: i64 = 0i64;
    while k < 5i64 {{
        let idx = base + k + 1i64;
        let v = blocking(() -> i64 => idx);
        let _ = atomic_fetch_add_ordered(total, v, MemoryOrder.AcqRel);
        k += 1i64;
    }}
}}

fn main() -> i32 {{
    let total = AtomicI64.new(0i64);
    pool_blk: {{
        var w: i64 = 0i64;
        while w < 40i64 {{
            let _t = go@pool_blk blocking_batch(total^, w * 5i64);
            w += 1i64;
        }}
    }}
    let threads_after = current_os_threads();
    // 200 blocking calls: sum 1..=200 = 20100.
    // Bounded M:N pool (<= 16) + bounded blocking pool (8) + main (1) <= 32 OS threads.
    if atomic_load_ordered(total^, MemoryOrder.Acquire) != 20100i64 {{ return 1; }}
    if threads_after < 2i64 || threads_after > 32i64 {{ return 2; }}
    return 0;
}}
"#
    );
    run_dual_native(&dir, "blocking_pool_stress", &src, 0);
}

#[test]
fn non_suspending_direct_abi_and_baremetal_decoupling_audit() {
    // 1. Non-suspending code keeps zero-cost direct ABI (§10.2) with zero executor runtime.
    let direct_src = r#"
fn add(a: i32, b: i32) -> i32 {
    return a + b;
}
fn main() -> i32 {
    return add(19, 23) - 42;
}
"#;
    let direct_lowered = zil_typeck::lower_sources(&[("main", direct_src)], None).expect("lower");
    let direct_cert =
        zil_solve::solve_module(&direct_lowered.module, zil_solve::Budget { steps: 100_000 })
            .expect("solve");
    let direct_verified = zil_check::check_module(
        direct_lowered.module,
        &direct_cert,
        zil_check::CheckBudget { steps: 100_000 },
    )
    .expect("check");
    let linux_triple = "x86_64-unknown-linux-gnu";
    let direct_ir =
        zil_backend_llvm::emit_verified_body_for_target(&direct_verified, true, linux_triple)
            .expect("emit direct IR");
    for forbidden in [
        "@__zil_async_pool_worker",
        "@__zil_async_park_i32",
        "@__zil_async_sleep_arm",
        "@__zil_async_blocking_worker",
        "@__zil_async_block_on",
    ] {
        assert!(
            !direct_ir.contains(forbidden),
            "non-suspending program must not emit `{forbidden}`"
        );
    }

    // 2. Bare-metal no-heap deployment check remains decoupled from host blocking pool (§10.3–§10.4).
    let bm_src = r#"
fn compute(x: i32) -> i32 with sync {
    return x * 2;
}
fn main() -> i32 {
    return compute(21) - 42;
}
"#;
    let bm_lowered = zil_typeck::lower_sources(&[("main", bm_src)], None).expect("lower bm");
    let bm_cert = zil_solve::solve_module(&bm_lowered.module, zil_solve::Budget { steps: 100_000 })
        .expect("solve bm");
    let bm_verified = zil_check::check_module(
        bm_lowered.module,
        &bm_cert,
        zil_check::CheckBudget { steps: 100_000 },
    )
    .expect("check bm");
    let bm_policy = zil_base::AsyncDeploymentPolicy {
        bare_metal: true,
        has_blocking_pool: false,
        no_heap: true,
        fallible_capacity: true,
        default_group_capacity: Some(4),
        ram_budget_bytes: Some(64 * 1024),
        emit_capacity_report: true,
    };
    let report = zil_check::check_async_deployment(bm_verified.module(), &bm_policy)
        .expect("bare-metal no-heap program must pass independent deployment check");
    assert!(report.total_ram_upper_bound <= 64 * 1024);
}

#[test]
fn chan_ring_wraparound_growth_and_batch_inline_cancel_native() {
    let dir = temp_dir("chan_ring_wrap_and_batch_cancel");
    let src = r#"
import std.task;

fn main() -> i32 {
    // 1. Exercise lazy ring growth (64 -> 128 -> 256 -> 512) with non-zero head wraparound.
    let ch = task.Chan::<i64>.new(512i64);
    var i: i64 = 0i64;
    while i < 40i64 {
        if !ch.send(i) { return 1; }
        i += 1i64;
    }
    // Advance head to 25 before forcing ring growth past 64.
    var expected: i64 = 0i64;
    while expected < 25i64 {
        ch.recv() match {
            Option.Some(v) => {
                if v != expected { return 2; }
            }
            Option.None() => { return 3; }
        };
        expected += 1i64;
    }
    while i < 537i64 {
        if !ch.send(i) { return 4; }
        i += 1i64;
    }
    if ch.len() != 512i64 { return 5; }
    // Verify strict FIFO order across wrapped growth.
    while expected < 537i64 {
        ch.recv() match {
            Option.Some(v) => {
                if v != expected { return 6; }
            }
            Option.None() => { return 7; }
        };
        expected += 1i64;
    }
    if ch.len() != 0i64 { return 8; }

    // 2. Coalesced wake baton passing when some parked receivers are cancelled concurrently.
    let ch2 = task.Chan::<i64>.new(4i64);
    let ready_r = AtomicI64.new(0i64);
    let cleaned_r = AtomicI64.new(0i64);
    let live_sum = AtomicI64.new(0i64);
    baton: {
        var canc_tasks: Vec<Task<@baton, i64>> = Vec.new();
        var live_tasks: Vec<Task<@baton, i64>> = Vec.new();
        var k: i64 = 0i64;
        while k < 16i64 {
            canc_tasks.push(go@baton {
                defer { let _ = atomic_fetch_add_ordered(cleaned_r^, 1i64, MemoryOrder.AcqRel); }
                let _ = atomic_fetch_add_ordered(ready_r^, 1i64, MemoryOrder.AcqRel);
                var got: i64 = 0i64;
                ch2.recv() match {
                    Option.Some(v) => { got = v; }
                    Option.None() => { got = 0i64; }
                };
                got
            });
            live_tasks.push(go@baton {
                let _ = atomic_fetch_add_ordered(ready_r^, 1i64, MemoryOrder.AcqRel);
                var got: i64 = -1i64;
                ch2.recv() match {
                    Option.Some(v) => {
                        let _ = atomic_fetch_add_ordered(live_sum^, v, MemoryOrder.AcqRel);
                        got = v;
                    }
                    Option.None() => { got = -1i64; }
                };
                got
            });
            k += 1i64;
        }
        while atomic_load_ordered(ready_r^, MemoryOrder.Acquire) < 32i64 {
            task.sleep_ms(1u64);
        }
        task.sleep_ms(2u64);
        // Cancel all 16 cancel-waiters while sending 16 messages for the 16 live receivers.
        loop {
            canc_tasks.pop() match {
                Option.Some(t) => { let _ = t.cancel(); }
                Option.None() => { break; }
            };
        }
        var m: i64 = 1i64;
        while m <= 16i64 {
            if !ch2.send(m) { return 9; }
            m += 1i64;
        }
        loop {
            live_tasks.pop() match {
                Option.Some(t) => {
                    if t.wait() <= 0i64 { return 10; }
                }
                Option.None() => { break; }
            };
        }
    }
    if atomic_load_ordered(cleaned_r^, MemoryOrder.Acquire) != 16i64 { return 11; }
    if atomic_load_ordered(live_sum^, MemoryOrder.Acquire) != 136i64 { return 12; }

    // 3. Batch scope cancel (two-pass broadcast + inline idle cancel) on 256 parked tasks.
    let never = task.Signal.new();
    let ready_s = AtomicI64.new(0i64);
    let cleaned_s = AtomicI64.new(0i64);
    let r = batch_cancel_scope(never^, ready_s^, cleaned_s^);
    r match {
        .ok(_) => { return 13; }
        .err(code) => {
            if code != 77 { return 14; }
        }
    };
    if atomic_load_ordered(cleaned_s^, MemoryOrder.Acquire) != 256i64 { return 15; }
    return 0;
}

fn batch_cancel_scope(never: task.Signal^, ready: AtomicI64^, cleaned: AtomicI64^) -> i32!i32 {
    batch: {
        var j: i64 = 0i64;
        while j < 256i64 {
            let _t = go@batch {
                defer { let _ = atomic_fetch_add_ordered(cleaned, 1i64, MemoryOrder.AcqRel); }
                let _ = atomic_fetch_add_ordered(ready, 1i64, MemoryOrder.AcqRel);
                never.wait();
            };
            j += 1i64;
        }
        while atomic_load_ordered(ready, MemoryOrder.Acquire) < 256i64 {
            task.sleep_ms(1u64);
        }
        task.sleep_ms(2u64);
        return .err(77);
    };
}
"#;
    run_dual_native(&dir, "chan_ring_wrap_and_batch_cancel", src, 0);
}

#[test]
fn work_stealing_scope_slab_drop_and_sharded_timers_native() {
    let dir = temp_dir("ws_slab_and_sharded_timers");
    let src = r#"
import std.task;

struct DropVal<@c> {
    counter: AtomicI64^c,
    weight: i64,
}

impl<@c> Drop for DropVal<@c> {
    fn drop(self~) {
        let _ = atomic_fetch_add_ordered(self.counter, self.weight, MemoryOrder.AcqRel);
    }
}

fn work_item(v: i64) -> i64 {
    yield_now();
    return v * 2i64;
}

fn make_drop_val<@c>(counter: AtomicI64^c) -> DropVal<@c> {
    return DropVal { counter: counter, weight: 1i64 };
}

fn timer_item(ms: u64, done: AtomicI64^) {
    task.sleep_ms(ms);
    let _ = atomic_fetch_add_ordered(done, 1i64, MemoryOrder.AcqRel);
}

fn fan_item(sig: task.Signal^, ready: AtomicI64^, woken: AtomicI64^) {
    let _ = atomic_fetch_add_ordered(ready, 1i64, MemoryOrder.AcqRel);
    let w = select {
        _ = sig.wait() => 1i64,
        _ = task.sleep_ms(30000u64) => 0i64,
    };
    let _ = atomic_fetch_add_ordered(woken, w, MemoryOrder.AcqRel);
}

fn spawn_nested_wave<@c>(counter: AtomicI64^c, count: i64) -> i64 {
    var acc: i64 = 0i64;
    nested: {
        var handles: Vec<Task<@nested, i64>> = Vec.new();
        let _ = handles.reserve(count);
        var i: i64 = 0i64;
        while i < count {
            handles.push(go@nested work_item(i + 1i64));
            i += 1i64;
        }
        // Spawn unawaited tasks returning DropVal to verify slab drain runs res_drop_fn.
        var d: i64 = 0i64;
        while d < 16i64 {
            let _unawaited = go@nested make_drop_val(counter);
            d += 1i64;
        }
        loop {
            handles.pop() match {
                Option.Some(t) => { acc += t.wait(); }
                Option.None() => { break; }
            };
        }
    }
    return acc;
}

fn main() -> i32 {
    // 1. Nested worker-thread spawning >256 tasks per worker (exercises local ring, overflow, steal, and slab Drop).
    let drops = AtomicI64.new(0i64);
    var total: i64 = 0i64;
    outer: {
        var waves: Vec<Task<@outer, i64>> = Vec.new();
        var w: i64 = 0i64;
        while w < 4i64 {
            waves.push(go@outer spawn_nested_wave(drops^, 320i64));
            w += 1i64;
        }
        loop {
            waves.pop() match {
                Option.Some(t) => { total += t.wait(); }
                Option.None() => { break; }
            };
        }
    }
    // Each wave sums 2*(1..=320) = 320*321 = 102720; 4 waves = 410880.
    if total != 410880i64 { return 1; }
    // 4 waves * 16 unawaited DropVal results must all be dropped cleanly on scope slab drain.
    if atomic_load_ordered(drops^, MemoryOrder.Acquire) != 64i64 { return 2; }

    // 2. 512-way Signal batch-splice wake + 16-shard timer arm/disarm mix.
    let sig = task.Signal.new();
    let ready = AtomicI64.new(0i64);
    let woken = AtomicI64.new(0i64);
    fan: {
        var i: i64 = 0i64;
        while i < 512i64 {
            let _t = go@fan fan_item(sig^, ready^, woken^);
            i += 1i64;
        }
        while atomic_load_ordered(ready^, MemoryOrder.Acquire) < 512i64 {
            task.sleep_ms(1u64);
        }
        sig.fire();
    }
    if atomic_load_ordered(woken^, MemoryOrder.Acquire) != 512i64 { return 3; }

    // 3. 64 concurrent short timers expiring across all 16 shards.
    let timers_done = AtomicI64.new(0i64);
    tgrp: {
        var j: i64 = 0i64;
        while j < 64i64 {
            let ms = u64((j % 4i64) + 1i64);
            let _t = go@tgrp timer_item(ms, timers_done^);
            j += 1i64;
        }
    }
    if atomic_load_ordered(timers_done^, MemoryOrder.Acquire) != 64i64 { return 4; }
    return 0;
}
"#;
    run_dual_native(&dir, "ws_slab_and_sharded_timers", src, 0);
}

#[test]
fn lockfree_mpmc_chan_capacities_close_and_drop_stress_native() {
    let dir = temp_dir("lockfree_mpmc_chan");
    let src = r#"
import std.task;

struct DropPayload<@c> {
    counter: AtomicI64^c,
    id: i64,
}

impl<@c> Drop for DropPayload<@c> {
    fn drop(self~) {
        let _ = atomic_fetch_add_ordered(self.counter, 1i64, MemoryOrder.AcqRel);
    }
}

fn prod(ch: task.Chan<i64>^, start: i64, count: i64) -> i64 {
    var i: i64 = 0i64;
    var sum: i64 = 0i64;
    while i < count {
        let v = start + i;
        if !ch.send(v) {
            return -1i64;
        }
        sum += v;
        i += 1i64;
    }
    return sum;
}

fn cons(ch: task.Chan<i64>^) -> i64 {
    var sum: i64 = 0i64;
    loop {
        ch.recv() match {
            Option.Some(v) => { sum += v; }
            Option.None() => { break; }
        };
    }
    return sum;
}

fn run_mpmc_case(cap: i64, per_prod: i64) -> bool {
    let ch = task.Chan::<i64>.new(cap);
    var sent_total: i64 = 0i64;
    var recv_total: i64 = 0i64;
    grp: {
        var consumers: Vec<Task<@grp, i64>> = Vec.new();
        var c: i64 = 0i64;
        while c < 4i64 {
            consumers.push(go@grp cons(ch^));
            c += 1i64;
        }
        pgrp: {
            var producers: Vec<Task<@pgrp, i64>> = Vec.new();
            var p: i64 = 0i64;
            while p < 4i64 {
                producers.push(go@pgrp prod(ch^, p * per_prod + 1i64, per_prod));
                p += 1i64;
            }
            loop {
                producers.pop() match {
                    Option.Some(t) => {
                        let s = t.wait();
                        if s < 0i64 { return false; }
                        sent_total += s;
                    }
                    Option.None() => { break; }
                };
            }
        }
        ch.close();
        loop {
            consumers.pop() match {
                Option.Some(t) => { recv_total += t.wait(); }
                Option.None() => { break; }
            };
        }
    }
    let n = 4i64 * per_prod;
    let expected = n * (n + 1i64) / 2i64;
    return sent_total == expected && recv_total == expected && ch.is_closed() && ch.len() == 0i64;
}

fn close_race_prod(ch: task.Chan<i64>^, sent_sum: AtomicI64^, rejected: AtomicI64^, base: i64) {
    var i: i64 = 0i64;
    while i < 2000i64 {
        let v = base + i + 1i64;
        if ch.send(v) {
            let _ = atomic_fetch_add_ordered(sent_sum, v, MemoryOrder.AcqRel);
        } else {
            let _ = atomic_fetch_add_ordered(rejected, 1i64, MemoryOrder.AcqRel);
            return;
        }
        i += 1i64;
    }
}

fn close_race_cons(ch: task.Chan<i64>^, recv_sum: AtomicI64^) {
    loop {
        ch.recv() match {
            Option.Some(v) => {
                let _ = atomic_fetch_add_ordered(recv_sum, v, MemoryOrder.AcqRel);
            }
            Option.None() => { return; }
        };
    }
}

fn run_drop_case<@c>(drops: AtomicI64^c) -> i32 {
    let ch_drop = task.Chan::<DropPayload<@c>>.new(5i64);
    var k: i64 = 0i64;
    while k < 5i64 {
        if !ch_drop.send(DropPayload { counter: drops, id: k }) {
            return 6;
        }
        k += 1i64;
    }
    // Receive 2 items (dropped at end of match arms), leave 3 unread in ring buffer.
    var r: i64 = 0i64;
    while r < 2i64 {
        ch_drop.recv() match {
            Option.Some(item) => {
                if item.id != r { return 7; }
            }
            Option.None() => { return 8; }
        };
        r += 1i64;
    }
    if ch_drop.len() != 3i64 { return 9; }
    return 0;
}

fn main() -> i32 {
    // 1. Cap=1, cap=3 (non-pow2), and cap=16 (pow2) under 4P x 4C contention.
    if !run_mpmc_case(1i64, 1500i64) { return 1; }
    if !run_mpmc_case(3i64, 2500i64) { return 2; }
    if !run_mpmc_case(16i64, 4000i64) { return 3; }

    // 2. Mid-flight close while producers & consumers are actively contending:
    // every item where send() returned true MUST be observed by a consumer before None.
    let ch_close = task.Chan::<i64>.new(3i64);
    let sent_sum = AtomicI64.new(0i64);
    let recv_sum = AtomicI64.new(0i64);
    let rejected = AtomicI64.new(0i64);
    cgrp: {
        var p: i64 = 0i64;
        while p < 4i64 {
            let _tp = go@cgrp close_race_prod(ch_close^, sent_sum^, rejected^, p * 10000i64);
            let _tc = go@cgrp close_race_cons(ch_close^, recv_sum^);
            p += 1i64;
        }
        task.sleep_ms(1u64);
        ch_close.close();
    }
    if atomic_load_ordered(sent_sum^, MemoryOrder.Acquire) != atomic_load_ordered(recv_sum^, MemoryOrder.Acquire) {
        return 4;
    }
    if !ch_close.is_closed() { return 5; }

    // 3. Non-Copy Drop payload: items received + unread items remaining when Chan drops
    // must all be dropped exactly once.
    let drops = AtomicI64.new(0i64);
    let rc = run_drop_case(drops^);
    if rc != 0 { return rc; }
    if atomic_load_ordered(drops^, MemoryOrder.Acquire) != 5i64 {
        return 10;
    }
    return 0;
}
"#;
    run_dual_native(&dir, "lockfree_mpmc_chan", src, 0);
}
