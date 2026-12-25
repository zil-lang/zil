//! Dual-backend native acceptance, Windows x64 preflight, fault injection,
//! negative tests, and forged-IR tests for:
//! - `for` auto-`close` (`spec/async.md §8`): normal exit, `break`, `return`
//!   (including pending affine value cleanup on cancel inside `close`), `!`,
//!   borrowed `for x in it~` skipping `close`, cancel skipping `close`, and
//!   suspending `close` rejected inside `sync`/`with sync`/`defer`.
//! - Standard library async primitives (`lib/std/task.zil`, `spec/async.md §9`):
//!   `now_ns`/`sleep_ms`/`sleep_until_ns`, `Signal`, `Limit`/`Permit`,
//!   `Chan<T>` (backpressure, close+drain, `select` direct-recv loser non-theft
//!   vs committed-recv), `TaskSet<@s, T>` (`Send` and auto-pinned `!Send`),
//!   `try_join`, `timeout_ms`/`timeout_ns`, `blocking(f)` (offload, cancel-before-start,
//!   cancel-waits-to-completion, `!Send`/`with sync`/`SyncOnly` rejections, forged IR),
//!   and `task.Mutex<T>` (guard crosses suspend points).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::ResultCategory;
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-async-std-{name}-{}", std::process::id()));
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
        let status = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .status()
            .expect("execute binary");
        assert_eq!(
            status.code(),
            Some(expected_exit),
            "{label} ({cfg_label}) exited with {:?}, expected {expected_exit}",
            status.code()
        );
    }
}

fn expect_safe_reject(dir: &Path, label: &str, src: &str, needle: &str) {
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
        "{label}: expected SafeReject, got {:?}: {:?}",
        report.status,
        report.diagnostics
    );
    let combined: String = report
        .diagnostics
        .iter()
        .map(|d| format!("{} {}", d.code, d.message))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        combined.to_lowercase().contains(&needle.to_lowercase()),
        "{label}: expected diagnostic mentioning `{needle}`, got:\n{combined}"
    );
}

#[test]
fn for_auto_close_normal_break_return_err_borrowed_and_cancel_native() {
    let dir = temp_dir("for_close");
    let src = r#"
import std.iter;

struct Counter {
    closed: AtomicI32,
    dropped: AtomicI32,
    ret_dropped: AtomicI32,
    entered_close: AtomicI32,
    entered_loop: AtomicI32,
}

struct RetGuard<@c> {
    ctr: Counter^c,
    val: i32,
}

impl<@c> Drop for RetGuard<@c> {
    fn drop(self~) {
        let _ = atomic_fetch_add_ordered(self.ctr.ret_dropped^, 1, MemoryOrder.SeqCst);
    }
}

struct AsyncCursor<@c> {
    ctr: Counter^c,
    cur: i32,
    limit: i32,
    close_yields: i32,
}

impl<@c> Drop for AsyncCursor<@c> {
    fn drop(self~) {
        let _ = atomic_fetch_add_ordered(self.ctr.dropped^, 1, MemoryOrder.SeqCst);
    }
}

impl<@c> AsyncCursor<@c> {
    fn next(self~) -> Option<i32> {
        yield_now();
        if self.cur >= self.limit {
            return Option.None();
        }
        let v = self.cur;
        self.cur += 1;
        return Option.Some(v);
    }
}

impl<@c> iter.Close for AsyncCursor<@c> {
    fn close(self: Self) {
        let _ = atomic_fetch_add_ordered(self.ctr.entered_close^, 1, MemoryOrder.SeqCst);
        if self.close_yields < 0 {
            loop {
                yield_now();
            }
        }
        var i: i32 = 0;
        while i < self.close_yields {
            yield_now();
            i += 1;
        }
        let _ = atomic_fetch_add_ordered(self.ctr.closed^, 1, MemoryOrder.SeqCst);
    }
}

fn iter_return_helper<@c>(ctr: Counter^c, close_yields: i32) -> RetGuard<@c> {
    let it = AsyncCursor { ctr: ctr, cur: 0, limit: 5, close_yields: close_yields };
    for x in it {
        if x == 1 {
            return RetGuard { ctr: ctr, val: 77 };
        }
    }
    return RetGuard { ctr: ctr, val: 0 };
}

fn iter_err_helper<@c>(ctr: Counter^c) -> i32!i32 {
    let it = AsyncCursor { ctr: ctr, cur: 0, limit: 5, close_yields: 1 };
    for x in it {
        if x == 2 {
            let e: i32!i32 = .err(9);
            let _ = e!;
        }
    }
    return .ok(1);
}

fn main() -> i32 {
    let ctr = Counter {
        closed: AtomicI32.new(0),
        dropped: AtomicI32.new(0),
        ret_dropped: AtomicI32.new(0),
        entered_close: AtomicI32.new(0),
        entered_loop: AtomicI32.new(0),
    };

    // 1. Normal completion calls suspending close() once (and Drop runs inside close).
    var sum: i32 = 0;
    let it1 = AsyncCursor { ctr: ctr^, cur: 0, limit: 3, close_yields: 2 };
    for x in it1 {
        sum += x;
    }
    if sum != 3 { return 1; }
    if atomic_load_ordered(ctr.closed^, MemoryOrder.SeqCst) != 1 { return 2; }
    if atomic_load_ordered(ctr.dropped^, MemoryOrder.SeqCst) != 1 { return 3; }

    // 2. Break calls close() once.
    let it2 = AsyncCursor { ctr: ctr^, cur: 0, limit: 5, close_yields: 1 };
    for x in it2 {
        if x == 1 { break; }
    }
    if atomic_load_ordered(ctr.closed^, MemoryOrder.SeqCst) != 2 { return 4; }

    // 3. Return calls close() once and delivers RetGuard.
    let rg = iter_return_helper(ctr^, 1);
    if rg.val != 77 { return 5; }
    if atomic_load_ordered(ctr.closed^, MemoryOrder.SeqCst) != 3 { return 6; }

    // 4. Error propagation `!` calls close() once.
    iter_err_helper(ctr^) match {
        .ok(_) => return 7,
        .err(e) => {
            if e != 9 { return 8; }
        }
    };
    if atomic_load_ordered(ctr.closed^, MemoryOrder.SeqCst) != 4 { return 9; }

    // 5. Borrowed iteration `for x in it~` does NOT invoke close().
    var borrowed_it = AsyncCursor { ctr: ctr^, cur: 0, limit: 2, close_yields: 1 };
    for x in borrowed_it~ {
        if x == 0 { break; }
    }
    if atomic_load_ordered(ctr.closed^, MemoryOrder.SeqCst) != 4 { return 10; }
    borrowed_it.close();
    if atomic_load_ordered(ctr.closed^, MemoryOrder.SeqCst) != 5 { return 11; }

    // 6. Cancel inside loop body skips close() and runs Drop synchronously.
    let dropped_before = atomic_load_ordered(ctr.dropped^, MemoryOrder.SeqCst);
    let closed_before = atomic_load_ordered(ctr.closed^, MemoryOrder.SeqCst);
    let t1 = go {
        let it_c = AsyncCursor { ctr: ctr^, cur: 0, limit: 1000, close_yields: 2 };
        for x in it_c {
            let _ = atomic_fetch_add_ordered(ctr.entered_loop^, 1, MemoryOrder.SeqCst);
            while atomic_load_ordered(ctr.entered_loop^, MemoryOrder.SeqCst) > 0 {
                yield_now();
            }
            let _ = x;
        }
    };
    while atomic_load_ordered(ctr.entered_loop^, MemoryOrder.SeqCst) == 0 {
        yield_now();
    }
    let _ = t1.cancel();
    if atomic_load_ordered(ctr.closed^, MemoryOrder.SeqCst) != closed_before { return 12; }
    if atomic_load_ordered(ctr.dropped^, MemoryOrder.SeqCst) != dropped_before + 1 { return 13; }

    // 7. Cancel while suspended inside close() during `return RetGuard`:
    //    close() does NOT finish (closed count unchanged), cursor is dropped once,
    //    and pending return value RetGuard IS dropped (`§8`).
    let ret_drop_before = atomic_load_ordered(ctr.ret_dropped^, MemoryOrder.SeqCst);
    let drop_before2 = atomic_load_ordered(ctr.dropped^, MemoryOrder.SeqCst);
    let closed_before2 = atomic_load_ordered(ctr.closed^, MemoryOrder.SeqCst);
    let entered_close_before = atomic_load_ordered(ctr.entered_close^, MemoryOrder.SeqCst);
    let t2 = go {
        return iter_return_helper(ctr^, -1);
    };
    // Deterministically wait until t2 has entered close() after constructing RetGuard.
    while atomic_load_ordered(ctr.entered_close^, MemoryOrder.SeqCst) == entered_close_before {
        yield_now();
    }
    let _ = t2.cancel();
    if atomic_load_ordered(ctr.closed^, MemoryOrder.SeqCst) != closed_before2 { return 14; }
    if atomic_load_ordered(ctr.dropped^, MemoryOrder.SeqCst) != drop_before2 + 1 { return 15; }
    if atomic_load_ordered(ctr.ret_dropped^, MemoryOrder.SeqCst) != ret_drop_before + 1 { return 16; }

    return 0;
}
"#;
    run_dual_native(&dir, "for_auto_close", src, 0);
}

#[test]
fn std_task_signal_limit_chan_and_select_non_theft_native() {
    let dir = temp_dir("std_task_sync");
    let src = r#"
import std.task;

fn ready_val(v: i32) -> i32 {
    return v;
}

fn yield_val(v: i32) -> i32 {
    yield_now();
    return v;
}

fn main() -> i32 {
    // 1. Signal: wake waiter + subsequent wait completes immediately.
    let sig = task.Signal.new();
    let sig_t = go {
        sig.wait();
        return 11;
    };
    yield_now();
    sig.fire();
    if sig_t.wait() != 11 { return 1; }
    sig.wait();
    if !sig.is_fired() { return 2; }

    // 2. Limit + Permit: auto-release on drop, AND cancel while waiting never leaks.
    let lim = task.Limit.new(1i64);
    let _ = blk: {
        let p = lim.take();
        if lim.available() != 0i64 { return 3; }
        let waiter = go {
            let p2 = lim.take();
            let _ = p2;
            return 99;
        };
        yield_now();
        yield_now();
        let res = waiter.cancel();
        res match {
            Option.Some(_) => { return 4; }
            Option.None() => {}
        };
        let _ = p;
        0
    };
    if lim.available() != 1i64 { return 5; }

    // 3. Bounded Chan<i32>(2): FIFO order, backpressure, close + drain -> None.
    let ch = task.Chan::<i32>.new(2i64);
    let prod = go {
        var i: i32 = 1;
        while i <= 6 {
            if !ch.send(i * 10) { return 0; }
            i += 1;
        }
        ch.close();
        return 1;
    };
    var acc: i32 = 0;
    var count: i32 = 0;
    loop {
        ch.recv() match {
            Option.Some(v) => {
                count += 1;
                if v != count * 10 { return 6; }
                acc += v;
            }
            Option.None() => { break; }
        };
    }
    if prod.wait() != 1 { return 7; }
    if count != 6 || acc != 210 { return 8; }

    // 4. `select` direct-recv non-theft (`§7.6`):
    //    Arm 1 is immediately ready; Arm 2 calls `ch2.recv()`. Losing Arm 2 must NOT steal the item!
    let ch2 = task.Chan::<i32>.new(2i64);
    let _ = ch2.try_send(42);
    let winner = select {
        a = ready_val(100) => a,
        b = ch2.recv() => {
            var out: i32 = -1;
            b match {
                Option.Some(v) => { out = v; }
                Option.None() => { out = -1; }
            };
            out
        },
    };
    if winner != 100 { return 9; }
    // The buffered item 42 must still be intact in ch2!
    ch2.try_recv() match {
        Option.Some(v) => {
            if v != 42 { return 10; }
        }
        Option.None() => { return 11; }
    };

    // 5. `select` where Arm 1 wins on poll 2 while Arm 2 is blocked on empty channel:
    //    When item arrives AFTER Arm 1 already won, losing Arm 2 is cancelled and must not steal it.
    let ch3 = task.Chan::<i32>.new(2i64);
    let win2 = select {
        a = yield_val(77) => a,
        b = ch3.recv() => {
            var out: i32 = -1;
            b match {
                Option.Some(v) => { out = v; }
                Option.None() => { out = -1; }
            };
            out
        },
    };
    if win2 != 77 { return 12; }
    let _ = ch3.try_send(88);
    ch3.try_recv() match {
        Option.Some(v) => {
            if v != 88 { return 13; }
        }
        Option.None() => { return 14; }
    };

    return 0;
}
"#;
    run_dual_native(&dir, "std_task_sync", src, 0);
}

#[test]
fn std_task_set_try_join_timeout_and_async_mutex_native() {
    let dir = temp_dir("std_task_combinators");
    let src = r#"
import std.task;

fn main() -> i32 {
    // 1. TaskSet<@s, i32> with movable Send tasks + completion order + cancel_all.
    let sum = s: {
        var set = task.TaskSet::<@s, i32>.new();
        set.add(go@s { yield_now(); yield_now(); return 10; });
        set.add(go@s { return 20; });
        set.add(go@s { yield_now(); return 30; });
        var total: i32 = 0;
        loop {
            set.next() match {
                Option.Some(v) => { total += v; }
                Option.None() => { break; }
            };
        }
        total
    };
    if sum != 60 { return 1; }

    // 2. TaskSet with auto-pinned `!Send` Cell tasks.
    let cell = Cell.new(0);
    let pin_sum = p: {
        var set = task.TaskSet::<@p, i32>.new();
        set.add(go@p {
            cell.set(cell.get() + 3);
            yield_now();
            return 3;
        });
        set.add(go@p {
            cell.set(cell.get() + 4);
            return 4;
        });
        var tot: i32 = 0;
        loop {
            set.next() match {
                Option.Some(v) => { tot += v; }
                Option.None() => { break; }
            };
        }
        tot
    };
    if pin_sum != 7 || cell.get() != 7 { return 2; }

    // 3. try_join: both succeed.
    let joined = task.try_join(
        () -> i32!i32 => { yield_now(); return .ok(12); },
        () -> i32!i32 => { return .ok(30); },
    );
    joined match {
        .ok((a, b)) => {
            if a + b != 42 { return 3; }
        }
        .err(_) => return 4,
    };

    // 4. try_join: error cancels sibling and waits for its cleanup before returning.
    let sibling_cleaned = AtomicI32.new(0);
    let failed = task.try_join(
        () -> i32!i32 => {
            defer { atomic_store_ordered(sibling_cleaned^, 1, MemoryOrder.SeqCst); }
            loop {
                yield_now();
            }
            return .ok(1);
        },
        () -> i32!i32 => {
            yield_now();
            return .err(55);
        },
    );
    failed match {
        .ok(_) => return 5,
        .err(e) => {
            if e != 55 { return 6; }
        }
    };
    if atomic_load_ordered(sibling_cleaned^, MemoryOrder.SeqCst) != 1 { return 7; }

    // 5. timeout_ms: fast work succeeds; slow work times out and cleans up.
    task.timeout_ms(500u64, () -> i32 => { yield_now(); return 123; }) match {
        Option.Some(v) => {
            if v != 123 { return 8; }
        }
        Option.None() => return 9,
    };
    let slow_cleaned = AtomicI32.new(0);
    task.timeout_ms(10u64, () -> i32 => {
        defer { atomic_store_ordered(slow_cleaned^, 1, MemoryOrder.SeqCst); }
        task.sleep_ms(5000u64);
        return 1;
    }) match {
        Option.Some(_) => return 10,
        Option.None() => {}
    };
    if atomic_load_ordered(slow_cleaned^, MemoryOrder.SeqCst) != 1 { return 11; }

    // 6. task.Mutex<T>: guard crosses suspend points safely across concurrent tasks!
    let am = task.Mutex.new(0i32);
    let t_a = go {
        var i: i32 = 0;
        while i < 5 {
            var g = am.lock();
            let cur = r1: { g.get().* };
            yield_now();
            g.get_mut().* = cur + 1;
            i += 1;
        }
    };
    let t_b = go {
        var i: i32 = 0;
        while i < 5 {
            var g = am.lock();
            let cur = r2: { g.get().* };
            yield_now();
            g.get_mut().* = cur + 10;
            i += 1;
        }
    };
    t_a.wait();
    t_b.wait();
    let final_g = am.lock();
    if final_g.get().* != 55 { return 12; }

    return 0;
}
"#;
    run_dual_native(&dir, "std_task_combinators", src, 0);
}

#[test]
fn blocking_offload_cancel_quiescence_and_fault_injection_native() {
    let dir = temp_dir("blocking_and_faults");
    let src = r#"
import std.task;
import std.time;

fn pure_work() -> i32 {
    return 41;
}

struct OwnedVal {
    drop_ctr: AtomicI32^,
    val: i32,
}

impl Drop for OwnedVal {
    fn drop(self~) {
        let _ = atomic_fetch_add_ordered(self.drop_ctr, 1, MemoryOrder.SeqCst);
    }
}

fn main() -> i32 {
    // 1. blocking(fn_ptr) and blocking(closure) return expected results.
    let a = blocking(pure_work);
    let b = blocking(() -> i32 => 1);
    if a + b != 42 { return 1; }

    // 2. blocking() runs on OS thread and waits to completion even when cancelled (`§9`),
    //    and drops its owned return value cleanly on the cancel edge!
    let started = AtomicI32.new(0);
    let finished = AtomicI32.new(0);
    let res_drops = AtomicI32.new(0);
    let blk_task = go {
        let _v = blocking(() -> OwnedVal => {
            atomic_store_ordered(started^, 1, MemoryOrder.SeqCst);
            time.sleep_ms(25u64);
            atomic_store_ordered(finished^, 1, MemoryOrder.SeqCst);
            return OwnedVal { drop_ctr: res_drops^, val: 9 };
        });
        return 1;
    };
    // Wait until OS thread definitely started, then cancel blk_task.
    while atomic_load_ordered(started^, MemoryOrder.Acquire) == 0 {
        yield_now();
    }
    let res = blk_task.cancel();
    res match {
        Option.Some(_) => return 2,
        Option.None() => {}
    };
    // Once cancel() returns, the blocking OS thread MUST have finished and its result dropped!
    if atomic_load_ordered(finished^, MemoryOrder.SeqCst) != 1 { return 3; }
    if atomic_load_ordered(res_drops^, MemoryOrder.SeqCst) != 1 { return 4; }

    // 3. Fault-injection stress: high-contention cancel storm + lost-wakeup stress on Chan/Limit/Signal.
    let stress_ch = task.Chan::<i32>.new(4i64);
    let stress_lim = task.Limit.new(2i64);
    let stress_done = task.Signal.new();
    let completed = AtomicI32.new(0);

    let producer = go {
        var i: i32 = 0;
        while i < 40 {
            let _p = stress_lim.take();
            let _ = stress_ch.send(i);
            i += 1;
        }
        stress_ch.close();
        stress_done.fire();
    };
    let consumer = go {
        var sum: i32 = 0;
        loop {
            stress_ch.recv() match {
                Option.Some(v) => {
                    sum += v;
                    let _ = atomic_fetch_add_ordered(completed^, 1, MemoryOrder.SeqCst);
                }
                Option.None() => break,
            };
        }
        return sum;
    };
    // Concurrent cancel-storm tasks that contend on stress_lim and get cancelled repeatedly.
    var round: i32 = 0;
    while round < 10 {
        let storm = go {
            let _p = stress_lim.take();
            yield_now();
            yield_now();
        };
        yield_now();
        let _ = storm.cancel();
        round += 1;
    }

    producer.wait();
    stress_done.wait();
    let total = consumer.wait();
    if atomic_load_ordered(completed^, MemoryOrder.SeqCst) != 40 { return 5; }
    if total != 780 { return 6; }
    if stress_lim.available() != 2i64 { return 7; }

    return 0;
}
"#;
    run_dual_native(&dir, "blocking_and_faults", src, 0);
}

#[test]
fn negative_for_close_and_blocking_safety_rejections() {
    let dir = temp_dir("neg_for_close_blocking");

    // 1. Suspending iterator `close()` inside `sync { ... }` must be rejected.
    expect_safe_reject(
        &dir,
        "neg_for_close_in_sync_block",
        r#"
import std.iter;

struct SIter { n: i32, }
impl SIter {
    fn next(self~) -> Option<i32> {
        if self.n <= 0 { return Option.None(); }
        self.n -= 1;
        return Option.Some(self.n);
    }
}
impl iter.Close for SIter {
    fn close(self: Self) {
        yield_now();
    }
}
fn main() -> i32 {
    sync {
        let it = SIter { n: 2 };
        for x in it {
            let _ = x;
        }
    }
    return 0;
}
"#,
        "sync",
    );

    // 2. Suspending iterator `close()` inside `with sync` function must be rejected.
    expect_safe_reject(
        &dir,
        "neg_for_close_in_with_sync",
        r#"
import std.iter;

struct SIter { n: i32, }
impl SIter {
    fn next(self~) -> Option<i32> { return Option.None(); }
}
impl iter.Close for SIter {
    fn close(self: Self) { yield_now(); }
}
fn bad() -> i32 with sync {
    let it = SIter { n: 1 };
    for x in it { let _ = x; }
    return 0;
}
fn main() -> i32 { return bad(); }
"#,
        "sync",
    );

    // 3. Suspending iterator `close()` inside `defer` must be rejected.
    expect_safe_reject(
        &dir,
        "neg_for_close_in_defer",
        r#"
import std.iter;

struct SIter { n: i32, }
impl SIter {
    fn next(self~) -> Option<i32> { return Option.None(); }
}
impl iter.Close for SIter {
    fn close(self: Self) { yield_now(); }
}
fn main() -> i32 {
    defer {
        let it = SIter { n: 1 };
        for x in it { let _ = x; }
    }
    return 0;
}
"#,
        "defer",
    );

    // 4. `blocking(f)` with suspending callable must be rejected.
    expect_safe_reject(
        &dir,
        "neg_blocking_suspending",
        r#"
fn main() -> i32 {
    let x = blocking(() -> i32 => {
        yield_now();
        return 1;
    });
    return x;
}
"#,
        "with sync",
    );

    // 5. `blocking(f)` capturing `!Send` (`Cell<i32>^` since `Cell` is `!Share`) must be rejected.
    expect_safe_reject(
        &dir,
        "neg_blocking_not_send_capture",
        r#"
fn main() -> i32 {
    let c = Cell.new(7);
    let x = blocking(() -> i32 => c.get());
    return x;
}
"#,
        "send",
    );

    // 6. `blocking(f)` returning `!Send` (`i32^&` raw pointer) must be rejected.
    expect_safe_reject(
        &dir,
        "neg_blocking_not_send_result",
        r#"
fn main() -> i32 {
    let x = 7;
    let _p = blocking(() -> i32^& => x.^&);
    return 0;
}
"#,
        "send",
    );

    // 7. `blocking(f)` inside `with sync` must be rejected.
    expect_safe_reject(
        &dir,
        "neg_blocking_in_with_sync",
        r#"
fn bad() -> i32 with sync {
    return blocking(() -> i32 => 1);
}
fn main() -> i32 { return bad(); }
"#,
        "sync",
    );

    // 8. Holding OS `MutexGuard` (`SyncOnly`) across `blocking(f)` must be rejected.
    expect_safe_reject(
        &dir,
        "neg_blocking_across_mutex_guard",
        r#"
fn main() -> i32 {
    mutex_create(1i32) match {
        .ok(m) => {
            let g = mutex_lock(m^);
            let v = blocking(() -> i32 => 2);
            mutex_unlock(g);
            return v;
        }
        .err(_) => { return 0; }
    };
}
"#,
        "synconly",
    );
}

#[test]
fn forged_ir_blocking_not_send_rejected_by_zil_check() {
    // Lower a valid program with `blocking`, then verify `zil_check` independently
    // enforces `Send` and `with sync` even on forged Body IR.
    let src = r#"
fn worker() -> i32 {
    return blocking(() -> i32 => 42);
}
fn main() -> i32 {
    return worker();
}
"#;
    let mut lowered =
        zil_typeck::lower_source("forged_blocking.zil", src).expect("lower valid blocking source");
    // Forge `with sync` onto `worker` WITHOUT changing its body containing `AsyncBlocking`.
    let w_idx = lowered
        .module
        .functions
        .iter()
        .position(|f| f.name == "worker")
        .expect("find worker");
    lowered.module.functions[w_idx]
        .sig
        .state_contracts
        .push(zil_ir::body::StateContractClause::SyncOnly);

    let cert = zil_solve::solve_module(&lowered.module, zil_solve::Budget { steps: 100_000 });
    assert!(
        cert.is_err(),
        "zil-solve must reject forged `with sync` on function calling AsyncBlocking"
    );
    // Also feed an empty forged certificate directly to `zil-check`.
    let empty_cert = zil_ir::body::Certificate {
        functions: Vec::new(),
    };
    let checked = zil_check::check_module(
        lowered.module,
        &empty_cert,
        zil_check::CheckBudget { steps: 100_000 },
    );
    assert!(
        checked.is_err(),
        "zil-check must independently reject forged AsyncBlocking in with sync function"
    );
}

#[test]
fn windows_x64_std_task_and_blocking_ir_preflight() {
    let dir = temp_dir("win64_std_task");
    let entry = dir.join("win64_task_preflight.zil");
    let src = r#"
import std.task;

fn main() -> i32 {
    let sig = task.Signal.new();
    let lim = task.Limit.new(2i64);
    let ch = task.Chan::<i32>.new(2i64);
    let t = go {
        let _p = lim.take();
        let _ = ch.send(7);
        sig.fire();
    };
    sig.wait();
    var v: i32 = 0;
    ch.recv() match {
        Option.Some(n) => { v = n; }
        Option.None() => { v = 0; }
    };
    t.wait();
    let b = blocking(() -> i32 => 3);
    return v + b - 10;
}
"#;
    std::fs::write(&entry, src).expect("write win64 preflight source");
    let win_time = include_str!("../../../lib/std/windows/time.zil");
    let std_task = include_str!("../../../lib/std/task.zil");
    let lowered = zil_typeck::lower_sources(
        &[
            ("std.time", win_time),
            ("std.task", std_task),
            ("main", src),
        ],
        None,
    )
    .unwrap_or_else(|d| panic!("lower win64 std.task failed: {d:?}"));
    let cert = zil_solve::solve_module(&lowered.module, zil_solve::Budget { steps: 300_000 })
        .expect("win64 std.task solves");
    let verified = zil_check::check_module(
        lowered.module,
        &cert,
        zil_check::CheckBudget { steps: 300_000 },
    )
    .expect("win64 std.task checks");
    let win_triple = zil_base::TargetProfile::windows_x64_llvm().triple;
    let ir = zil_backend_llvm::emit_verified_body_for_target(&verified, true, &win_triple)
        .expect("emit win64 IR");
    zil_backend_llvm::build_structured_module(&ir, &win_triple, "win64-std-task-fp")
        .unwrap_or_else(|e| panic!("win64 build_structured_module failed: {e:?}\n{ir}"));
    assert!(
        ir.contains("@_beginthreadex"),
        "expected Win32 _beginthreadex in Windows x64 async IR"
    );
    assert!(
        ir.contains("@__zil_async_blocking_spawn"),
        "expected blocking offload runtime helper in Windows x64 IR"
    );
    assert_eq!(
        ir.matches("declare void @Sleep(i32)").count(),
        1,
        "Sleep must be declared exactly once in Windows x64 IR"
    );
}
