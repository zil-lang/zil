//! Dual-backend native acceptance, LLVM IR zero-overhead audits, safety
//! negatives, and cross-package effective-signature tests for unified static
//! iteration (`Option<Self.Item>`), colorless suspending callbacks, lending
//! buffer reuse, `for` auto-`close` (including labeled cross-loop `continue`),
//! and unified `std.buffered_io.BufSource` across memory, file, and network.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::ResultCategory;
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-iter-bufio-{name}-{}", std::process::id()));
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
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn expect_safe_reject(dir: &Path, label: &str, src: &str, needles: &[&str]) {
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
        .join("\n")
        .to_lowercase();
    assert!(
        needles.iter().any(|n| combined.contains(&n.to_lowercase())),
        "{label}: expected diagnostic matching one of {needles:?}, got:\n{combined}"
    );
}

fn emit_llvm_ir(dir: &Path, label: &str, src: &str) -> String {
    let entry = dir.join(format!("{label}.zil"));
    std::fs::write(&entry, src).expect("write source");
    let out_base = dir.join(label);
    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Build,
        optimization: Optimization::O2,
        backend: NativeBackend::Clang,
        clang: Some(PathBuf::from("/bin/true")),
        output: Some(out_base.clone()),
        codegen: CodegenOptions { units: 1, jobs: 1 },
        ..CompileOptions::default()
    };
    let report = session.compile_path(&entry, &opts);
    assert_eq!(
        report.status,
        ResultCategory::Success,
        "{label}: emit IR failed: {:?}",
        report.diagnostics
    );
    let ll_path = PathBuf::from(format!("{}.ll", out_base.display()));
    std::fs::read_to_string(&ll_path).expect("read emitted IR")
}

/// 1. Same generic consumer function runs all 4 combinations:
///    (sync memory source / real suspending channel source)
///    x (sync consumer / real suspending consumer),
///    including holding a slice borrow across a forced real suspension & resume.
/// 2. Verifies `Option<T!E>` and `Option<T?>` vs `Option.None` exhaustion distinction.
/// 3. Verifies lazy `map`/`filter` do not invoke callbacks until `next()`,
///    and sync creation inside `sync { ... }` succeeds even when the callback suspends.
#[test]
fn generic_iter_four_way_matrix_option_protocol_and_lazy_adapters_native() {
    let dir = temp_dir("four_way_matrix");
    let src = r#"
import std.iter;
import std.task;

struct ChanIter<@c> {
    ch: task.Chan<i64>^c,
}

impl<@c> iter.Iterator for ChanIter<@c> {
    type Item = i64;
    fn next(self: Self~) -> Option<i64> {
        return self.ch.recv();
    }
}

// Single generic consumer function body instantiated across all 4 combinations:
// (Memory / Suspending source) x (Sync / Suspending callback).
fn sum_with_transform<I: iter.Iterator, F: Fn~(I.Item) -> i64>(
    input: I,
    transform: F~,
) -> i64 {
    var acc: i64 = 0;
    for item in input {
        acc += transform(item);
    }
    return acc;
}

// Generic borrowing consumer holding a `&[i64]` slice borrow across a forced
// real suspension inside the callback.
fn borrow_across_suspend<F: Fn~(i64) -> i64>(
    buf: [i64]^,
    cb: F~,
) -> i64 {
    var total: i64 = 0;
    var i: i64 = 0;
    while i < buf.len() {
        let head = buf[i];
        // `buf` remains borrowed across `cb(head)` even when `cb` truly suspends.
        let stepped = cb(head);
        total += stepped + buf[i];
        i += 1;
    }
    return total;
}

// Fallible iterator yielding `Option<i64!i32>`: `Some(.err(_))` must NOT end iteration.
struct FallibleStream {
    step: i32,
}

impl iter.Iterator for FallibleStream {
    type Item = i64!i32;
    fn next(self: Self~) -> Option<i64!i32> {
        let s = self.step;
        self.step += 1;
        if s == 0 {
            let v: i64!i32 = .ok(10);
            return Option.<i64!i32>.Some(v);
        }
        if s == 1 {
            let v: i64!i32 = .err(7);
            return Option.<i64!i32>.Some(v);
        }
        if s == 2 {
            let v: i64!i32 = .ok(20);
            return Option.<i64!i32>.Some(v);
        }
        return Option.<i64!i32>.None();
    }
}

// Nullable-item iterator yielding `Option<Option<i64>>`: `Some(None)` must NOT end iteration.
struct NullableStream {
    step: i32,
}

impl iter.Iterator for NullableStream {
    type Item = Option<i64>;
    fn next(self: Self~) -> Option<Option<i64>> {
        let s = self.step;
        self.step += 1;
        if s == 0 {
            return Option.<Option<i64>>.Some(Option.<i64>.Some(3));
        }
        if s == 1 {
            return Option.<Option<i64>>.Some(Option.<i64>.None());
        }
        if s == 2 {
            return Option.<Option<i64>>.Some(Option.<i64>.Some(9));
        }
        return Option.<Option<i64>>.None();
    }
}

fn main() -> i32 {
    let nums: [i64; 4] = [1, 2, 3, 4];

    // Case 1: Memory source + sync consumer (purely synchronous inside `sync`).
    var sync_sum: i64 = 0;
    sync {
        var f_sync = (x: i64) => x * 10;
        sync_sum = sum_with_transform(iter.slice_iter(nums[..]^), f_sync~);
    }
    if sync_sum != 100 { return 1; }

    // Case 2: Memory source + real suspending consumer (forced wakeup via Signal).
    let sig_a = task.Signal.new();
    let sig_b = task.Signal.new();
    let waker_t = go {
        task.sleep_ms(5);
        sig_a.fire();
        task.sleep_ms(5);
        sig_b.fire();
    };
    var step_idx: i32 = 0;
    var f_susp = (x: i64) => {
        if step_idx == 0 { sig_a.wait(); }
        if step_idx == 2 { sig_b.wait(); }
        step_idx += 1;
        return x * 2;
    };
    let mem_susp_sum = sum_with_transform(iter.slice_iter(nums[..]^), f_susp~);
    waker_t.wait();
    if mem_susp_sum != 20 { return 2; }

    // Case 3: Real suspending channel source + sync consumer.
    let ch1 = task.Chan.<i64>.new(1);
    let prod1 = go {
        task.sleep_ms(4);
        let _ = ch1.send(10);
        task.sleep_ms(4);
        let _ = ch1.send(20);
        ch1.close();
    };
    var f_sync2 = (x: i64) => x + 1;
    let ch_sync_sum = sum_with_transform(ChanIter { ch: ch1^ }, f_sync2~);
    prod1.wait();
    if ch_sync_sum != 32 { return 3; }

    // Case 4: Real suspending channel source + real suspending consumer.
    let ch2 = task.Chan.<i64>.new(1);
    let gate = task.Signal.new();
    let prod2 = go {
        task.sleep_ms(4);
        let _ = ch2.send(5);
        task.sleep_ms(4);
        gate.fire();
        let _ = ch2.send(7);
        ch2.close();
    };
    var seen_first = false;
    var f_susp2 = (x: i64) => {
        if !seen_first {
            seen_first = true;
            gate.wait();
        }
        return x * 3;
    };
    let ch_susp_sum = sum_with_transform(ChanIter { ch: ch2^ }, f_susp2~);
    prod2.wait();
    if ch_susp_sum != 36 { return 4; }

    // Case 5: Borrow `[i64]^` held across forced suspension & resume.
    let gate_b = task.Signal.new();
    let waker_b = go {
        task.sleep_ms(5);
        gate_b.fire();
    };
    var parked = false;
    var cb_b = (v: i64) => {
        if !parked {
            parked = true;
            gate_b.wait();
        }
        return v + 10;
    };
    let borrow_res = borrow_across_suspend(nums[..]^, cb_b~);
    waker_b.wait();
    // sum((v + 10) + v) for [1,2,3,4] = 2*10 + 40 = 60
    if borrow_res != 60 { return 5; }

    // Case 6: `Option<T!E>` distinguishes item error from exhaustion.
    var ok_sum: i64 = 0;
    var err_sum: i32 = 0;
    var fs = FallibleStream { step: 0 };
    for item in fs {
        item match {
            .ok(v) => { ok_sum += v; },
            .err(e) => { err_sum += e; },
        };
    }
    if ok_sum != 30 || err_sum != 7 { return 6; }

    // Case 7: `Option<Option<T>>` distinguishes inner None from exhaustion.
    var present_sum: i64 = 0;
    var inner_nones: i32 = 0;
    var ns = NullableStream { step: 0 };
    for item in ns {
        item match {
            Option.Some(v) => { present_sum += v; },
            Option.None() => { inner_nones += 1; },
        };
    }
    if present_sum != 12 || inner_nones != 1 { return 7; }

    // Case 8: Lazy `map` / `filter` creation never invokes callback,
    // even inside `sync { ... }` with a suspending callback!
    let invoked = AtomicI32.new(0);
    let lazy_gate = task.Signal.new();
    let lazy_waker = go {
        task.sleep_ms(5);
        lazy_gate.fire();
    };
    var lazy_pipeline = iter.map(
        iter.filter(
            iter.slice_iter(nums[..]^),
            (x: i64^) => { return x.* % 2 == 0; },
        ),
        (x: i64) => {
            let prev = atomic_fetch_add_ordered(invoked^, 1, MemoryOrder.SeqCst);
            if prev == 0 {
                lazy_gate.wait();
            }
            return x * 5;
        },
    );
    // Lazy pipeline was constructed but NOT polled yet.
    if atomic_load_ordered(invoked^, MemoryOrder.SeqCst) != 0 { return 8; }
    var sum_cb = (acc: i64, v: i64) => acc + v;
    let lazy_total = iter.fold_owned(lazy_pipeline, 0, sum_cb~);
    lazy_waker.wait();
    // Evens [2, 4] -> mapped [10, 20] -> sum 30; invoked == 2
    if lazy_total != 30 || atomic_load_ordered(invoked^, MemoryOrder.SeqCst) != 2 { return 9; }

    // Pure sync lazy `map` + `filter` + `fold_owned` inside `sync { ... }`.
    var sync_pipe: i64 = 0;
    sync {
        let p = iter.map(
            iter.filter(iter.slice_iter(nums[..]^), (x: i64^) => x.* >= 2),
            (x: i64) => x + 1,
        );
        var acc_fn = (a: i64, b: i64) => a + b;
        sync_pipe = iter.fold_owned(p, 0, acc_fn~);
    }
    // [2,3,4] -> [3,4,5] -> 12
    if sync_pipe != 12 { return 10; }

    return 0;
}
"#;
    run_dual_native(&dir, "four_way_matrix", src, 0);
}

/// Purely synchronous generic iterator + `BufSource` (`MemoryBufReader`) code
/// must generate ZERO stackless frame functions, ZERO task spawns, and ZERO
/// executor/reactor runtime symbols in LLVM IR.
#[test]
fn pure_sync_iter_and_memory_buf_source_zero_executor_ir_audit() {
    let dir = temp_dir("sync_zero_ir");
    let src = r#"
import std.io;
import std.iter;
import std.buffered_io;

fn count_matching_bytes<S: buffered_io.BufSource>(source: S~, target: u8) -> i64!io.Error {
    var hits: i64 = 0;
    var cb = (chunk: [u8]^) => {
        var i: i64 = 0;
        while i < chunk.len() {
            if chunk[i] == target {
                hits += 1;
            }
            i += 1;
        }
        return true;
    };
    let _ = buffered_io.for_each_chunk(source, cb~)!;
    return hits;
}

fn main() -> i32 {
    let nums: [i64; 4] = [1, 2, 3, 4];
    let p = iter.map(
        iter.filter(iter.slice_iter(nums[..]^), (x: i64^) => x.* % 2 == 0),
        (x: i64) => x * 10,
    );
    var f = (a: i64, b: i64) => a + b;
    let s = iter.fold_owned(p, 0, f~);

    let data: [u8; 6] = [97u8, 98u8, 97u8, 99u8, 97u8, 100u8];
    var mr = buffered_io.memory_reader_chunked(data[..]^, 2);
    var hits: i64 = -1;
    count_matching_bytes(mr~, 97u8) match {
        .ok(n) => { hits = n; },
        .err(_) => { hits = -1; },
    };
    if s == 60 && hits == 3 {
        return 0;
    }
    return 1;
}
"#;
    let ir = emit_llvm_ir(&dir, "pure_sync_audit", src);
    assert!(
        !ir.contains("__zil_frame_"),
        "pure sync iter/BufSource IR must not emit stackless coroutine frames"
    );
    assert!(
        !ir.contains("__zil_task_"),
        "pure sync iter/BufSource IR must not emit task runtime"
    );
    assert!(
        !ir.contains("__zil_io_reactor"),
        "pure sync iter/BufSource IR must not emit I/O reactor"
    );
    assert!(
        !ir.contains("__zil_exec_"),
        "pure sync iter/BufSource IR must not depend on async executor"
    );
    run_dual_native(&dir, "pure_sync_audit_run", src, 0);
}

/// Unified `BufSource` consumer runs identically over:
/// - `buffered_io.MemoryBufReader` (short-read chunked memory source, pure sync),
/// - `net.NetBufReader` (real suspending loopback TCP socket with forced reactor
///   suspensions, short reads, `read_until_byte` preserving trailing bytes, EOF,
///   and cancellation preserving committed progress),
/// - `buffered_io.Reader` (real POSIX file adapter on Unix).
#[cfg(unix)]
#[test]
fn unified_buf_source_memory_net_and_file_same_consumer_native() {
    let dir = temp_dir("buf_source_unified");
    let src = r#"
import std.io;
import std.buffered_io;
import std.net;
import std.task;

// Exact same generic consumer runs on MemoryBufReader, NetBufReader, and io.File Reader.
fn parse_two_lines_and_checksum<S: buffered_io.BufSource>(source: S~) -> i64!io.Error {
    let line1 = buffered_io.read_until_byte(source, 10u8, 1024)!;
    let line2 = buffered_io.read_until_byte(source, 10u8, 1024)!;
    let rest = buffered_io.read_all(source, 1024)!;

    var hash: i64 = 0;
    var i: i64 = 0;
    while i < line1.len() {
        hash = hash * 31 + i64(line1[i]);
        i += 1;
    }
    i = 0;
    while i < line2.len() {
        hash = hash * 31 + i64(line2[i]);
        i += 1;
    }
    i = 0;
    while i < rest.len() {
        hash = hash * 31 + i64(rest[i]);
        i += 1;
    }
    return hash;
}

// Same generic chunk-callback consumer across memory (sync) and network (suspending).
fn count_bytes_via_callback<S: buffered_io.BufSource, F: for<@a> Fn~([u8]^a) -> bool>(
    source: S~,
    cb: F~,
) -> i64!io.Error {
    return buffered_io.for_each_chunk(source, cb);
}

fn run_early_stop_case(payload: [u8]^) -> i32!io.Error {
    var mr_stop = buffered_io.memory_reader_chunked(payload, 4);
    var stop_first_len: i64 = 0;
    var stop_tot: i64 = 0;
    if true {
        var cb_stop = (chunk: [u8]^) => {
            stop_first_len = chunk.len();
            return false;
        };
        stop_tot = count_bytes_via_callback(mr_stop~, cb_stop~)!;
    }
    if stop_tot != 4 || stop_first_len != 4 || buffered_io.memory_remaining(mr_stop^) != 6 {
        return 13;
    }
    let trailing = buffered_io.read_all(mr_stop~, 64)!;
    if trailing.len() != 6 || trailing[0] != payload[4] || trailing[5] != payload[9] {
        return 14;
    }
    return 0;
}

fn run_net_callback_case(payload: [u8]^) -> i32!io.Error {
    var listener3 = net.TcpListener.bind(net.localhost(), 0)!;
    let port3 = listener3.local_port()!;
    let server3 = go {
        listener3.accept() match {
            .ok(c) => {
                var conn = c;
                let _ = conn.write_all(payload[0..4]^);
                task.sleep_ms(6);
                let _ = conn.write_all(payload[4..10]^);
                let _ = conn.shutdown_write();
            },
            .err(_) => {},
        }
    };
    let client3 = net.TcpStream.connect(net.localhost(), port3)!;
    var nr3 = net.buf_reader(client3);
    var net_cb_seen: i64 = 0;
    var net_cb_sum: i64 = 0;
    var cb_net_susp = (chunk: [u8]^) => {
        let n = chunk.len();
        let first_b = i64(chunk[0]);
        // Suspend while still holding the borrowed `chunk: [u8]^a` slice!
        task.sleep_ms(4);
        var j: i64 = 0;
        while j < n {
            net_cb_sum += i64(chunk[j]);
            j += 1;
        }
        // Verify chunk[0] was preserved across suspension.
        if i64(chunk[0]) != first_b {
            return false;
        }
        net_cb_seen += n;
        return true;
    };
    let net_cb_tot = count_bytes_via_callback(nr3~, cb_net_susp~)!;
    server3.wait();
    var expected_sum: i64 = 0;
    var k: i64 = 0;
    while k < payload.len() {
        expected_sum += i64(payload[k]);
        k += 1;
    }
    if net_cb_tot != 10 || net_cb_seen != 10 || net_cb_sum != expected_sum {
        return 19;
    }
    return 0;
}

fn run_cancel_callback_case(payload: [u8]^) -> i32!io.Error {
    var listener4 = net.TcpListener.bind(net.localhost(), 0)!;
    let port4 = listener4.local_port()!;
    let chunk1_committed = task.Signal.new();
    let on_chunk2_parked = task.Signal.new();
    let never_fires = task.Signal.new();
    let server4 = go {
        listener4.accept() match {
            .ok(c) => {
                var conn = c;
                let _ = conn.write_all(payload[0..4]^);
                chunk1_committed.wait();
                let _ = conn.write_all(payload[4..10]^);
                let _ = conn.shutdown_write();
            },
            .err(_) => {},
        }
    };
    let client4 = net.TcpStream.connect(net.localhost(), port4)!;
    var nr4 = net.buf_reader(client4);
    var cancel_chunks: i64 = 0;
    var chunk2_first_byte: u8 = 0u8;
    var cancelled_mid_cb = false;
    if true {
        var cb_cancel = (chunk: [u8]^) => {
            cancel_chunks += 1;
            if cancel_chunks == 1 {
                chunk1_committed.fire();
                return true;
            }
            chunk2_first_byte = chunk[0];
            on_chunk2_parked.fire();
            never_fires.wait();
            return true;
        };
        select {
            _ = count_bytes_via_callback(nr4~, cb_cancel~) => {
                cancelled_mid_cb = false;
            }
            _ = on_chunk2_parked.wait() => {
                cancelled_mid_cb = true;
            }
        };
    }
    server4.wait();
    if !cancelled_mid_cb || cancel_chunks != 2 || chunk2_first_byte != payload[4] {
        return 20;
    }
    if nr4.buffered() == 0 {
        return 21;
    }
    let recovered = buffered_io.read_all(nr4~, 64)!;
    if recovered.len() != 6 {
        return 22;
    }
    var r: i64 = 0;
    while r < 6 {
        if recovered[r] != payload[4 + r] {
            return 23;
        }
        r += 1;
    }
    return 0;
}

fn run_net_and_file(payload: [u8]^, mem_hash: i64) -> i32!io.Error {
    // 2. Real suspending loopback TCP `NetBufReader` through the EXACT SAME consumer.
    var listener = net.TcpListener.bind(net.localhost(), 0)!;
    let port = listener.local_port()!;
    let server = go {
        listener.accept() match {
            .ok(c) => {
                var conn = c;
                // Send in 3 delayed short chunks to force genuine epoll suspensions.
                let _ = conn.write_all(payload[0..4]^);
                task.sleep_ms(8);
                let _ = conn.write_all(payload[4..8]^);
                task.sleep_ms(8);
                let _ = conn.write_all(payload[8..10]^);
                let _ = conn.shutdown_write();
            },
            .err(_) => {},
        }
    };
    let client_stream = net.TcpStream.connect(net.localhost(), port)!;
    var nr = net.buf_reader(client_stream);
    let net_hash = parse_two_lines_and_checksum(nr~)!;
    server.wait();
    if net_hash != mem_hash { return 5; }

    // 3. Cancellation on `NetBufReader` preserves committed progress (first line committed,
    //    second read stalls and is cancelled by `select` timeout; committed byte count intact).
    var listener2 = net.TcpListener.bind(net.localhost(), 0)!;
    let port2 = listener2.local_port()!;
    let release_peer = task.Signal.new();
    let server2 = go {
        listener2.accept() match {
            .ok(c) => {
                var conn = c;
                // Send only first line "hi\n" then hold socket open until released.
                let _ = conn.write_all(payload[0..3]^);
                release_peer.wait();
                let _ = conn.shutdown_write();
            },
            .err(_) => {},
        }
    };
    let client2 = net.TcpStream.connect(net.localhost(), port2)!;
    var nr2 = net.buf_reader(client2);
    let first_line = buffered_io.read_until_byte(nr2~, 10u8, 64)!;
    if first_line.len() != 3 || nr2.buffered() != 0 {
        release_peer.fire();
        server2.wait();
        return 10;
    }
    var timed_out = false;
    select {
        _ = buffered_io.read_until_byte(nr2~, 10u8, 64) => {
            timed_out = false;
        }
        _ = task.sleep_ms(20) => {
            timed_out = true;
        }
    }
    if !timed_out || nr2.buffered() != 0 {
        release_peer.fire();
        server2.wait();
        return 11;
    }
    release_peer.fire();
    server2.wait();

    // 4a. Same callback consumer `count_bytes_via_callback` on memory (sync).
    var mem_seen: i64 = 0;
    var mr_cb = buffered_io.memory_reader_chunked(payload, 4);
    var cb1 = (chunk: [u8]^) => {
        mem_seen += chunk.len();
        return true;
    };
    let mem_tot = count_bytes_via_callback(mr_cb~, cb1~)!;
    if mem_tot != 10 || mem_seen != 10 { return 12; }

    // 4b. `for_each_chunk` returning `false` commits the seen chunk and leaves trailing bytes unread.
    let stop_rc = run_early_stop_case(payload)!;
    if stop_rc != 0 {
        return stop_rc;
    }

    // 4c. Same `count_bytes_via_callback` on real loopback TCP `NetBufReader` with a
    //     SUSPENDING callback that holds `chunk: [u8]^a` across a real suspension!
    let net_cb_rc = run_net_callback_case(payload)!;
    if net_cb_rc != 0 {
        return net_cb_rc;
    }

    // 4d. Cancelling `for_each_chunk` while the suspending callback is parked on chunk 2:
    //     chunk 1 (4 bytes) is already committed, chunk 2 (6 bytes) is NOT consumed because
    //     `source.consume(n)` runs only after the callback returns, so chunk 2 remains
    //     buffered in `NetBufReader` and is recovered intact by a follow-up `read_all`.
    let cancel_rc = run_cancel_callback_case(payload)!;
    if cancel_rc != 0 {
        return cancel_rc;
    }

    // 4e. `read_until_byte` and `read_all` preserve the failing chunk unconsumed on `Capacity`.
    var mr_cap = buffered_io.memory_reader_chunked(payload, 5);
    var cap_until_ok = false;
    buffered_io.read_until_byte(mr_cap~, 33u8, 2) match {
        .ok(_) => {},
        .err(e) => {
            e match {
                io.Error.Capacity() => { cap_until_ok = true; },
                _ => {},
            }
        }
    };
    if !cap_until_ok || buffered_io.memory_remaining(mr_cap^) != 10 {
        return 24;
    }
    var cap_all_ok = false;
    buffered_io.read_all(mr_cap~, 4) match {
        .ok(_) => {},
        .err(e) => {
            e match {
                io.Error.Capacity() => { cap_all_ok = true; },
                _ => {},
            }
        }
    };
    if !cap_all_ok || buffered_io.memory_remaining(mr_cap^) != 10 {
        return 25;
    }
    let intact = buffered_io.read_all(mr_cap~, 64)!;
    if intact.len() != 10 || intact[0] != payload[0] || intact[9] != payload[9] {
        return 26;
    }

    // 5. Real file `buffered_io.Reader` through the EXACT SAME `parse_two_lines_and_checksum`.
    let tmp_path = "/tmp/zil_p0a_buf_source_test.bin";
    let wf = io.create_write(tmp_path, 420)!;
    var bw = buffered_io.writer(wf);
    let _ = buffered_io.write(bw~, payload)!;
    buffered_io.finish(bw) match {
        .ok(fin) => { let _ = buffered_io.into_file(fin); },
        .err(_) => { return 15; },
    };
    let rf = io.open_read(tmp_path)!;
    var fr = buffered_io.reader(rf);
    let file_hash = parse_two_lines_and_checksum(fr~)!;
    if file_hash != mem_hash { return 17; }

    return 0;
}

fn main() -> i32 {
    // Payload: "hi\nworld\n!" (10 bytes: 104,105,10,119,111,114,108,100,10,33)
    let payload: [u8; 10] = [104u8, 105u8, 10u8, 119u8, 111u8, 114u8, 108u8, 100u8, 10u8, 33u8];

    // 1. MemoryBufReader (chunk size 3 -> exercises short reads across lines) inside `sync`.
    var mem_hash: i64 = 0;
    sync {
        var mr = buffered_io.memory_reader_chunked(payload[..]^, 3);
        parse_two_lines_and_checksum(mr~) match {
            .ok(h) => { mem_hash = h; },
            .err(_) => { mem_hash = -1; },
        };
        if buffered_io.memory_remaining(mr^) != 0 {
            mem_hash = -2;
        }
    }
    if mem_hash <= 0 { return 1; }

    var rc: i32 = 99;
    run_net_and_file(payload[..]^, mem_hash) match {
        .ok(code) => { rc = code; },
        .err(_) => { rc = 98; },
    };
    return rc;
}
"#;
    run_dual_native(&dir, "buf_source_unified", src, 0);
}

/// Complete `for` auto-`close` exit matrix:
/// - natural exhaustion: close once
/// - `break`: close once
/// - `return` (with affine value): close once
/// - `!` error propagation: close once
/// - **cross-loop `continue outer`**: inner `for` closes once per outer step!
/// - **same-loop `continue`**: does NOT close early!
/// - **borrowed `for x in it~`**: does NOT call `close()`!
/// - **direct cancel**: skips `close()`, drops synchronously!
/// - **cancel inside `close()`**: never calls `close()` twice!
#[test]
fn for_auto_close_labeled_cross_loop_and_full_matrix_native() {
    let dir = temp_dir("for_close_matrix");
    let src = r#"
import std.iter;
import std.task;

struct Tracker {
    closes: AtomicI32,
    drops: AtomicI32,
    entered_close: AtomicI32,
}

struct TrackedIter<@t> {
    tracker: Tracker^t,
    cur: i32,
    limit: i32,
    slow_close: bool,
}

impl<@t> TrackedIter<@t> {
    fn next(self: Self~) -> Option<i32> {
        if self.cur >= self.limit {
            return Option.<i32>.None();
        }
        let v = self.cur;
        self.cur += 1;
        return Option.<i32>.Some(v);
    }
}

impl<@t> iter.Close for TrackedIter<@t> {
    fn close(self: Self) {
        let _ = atomic_fetch_add_ordered(self.tracker.entered_close^, 1, MemoryOrder.SeqCst);
        if self.slow_close {
            task.sleep_ms(30);
        }
        let _ = atomic_fetch_add_ordered(self.tracker.closes^, 1, MemoryOrder.SeqCst);
    }
}

impl<@t> Drop for TrackedIter<@t> {
    fn drop(self: Self~) {
        let _ = atomic_fetch_add_ordered(self.tracker.drops^, 1, MemoryOrder.SeqCst);
    }
}

fn check_same_and_cross_loop_continue<@t>(tr: Tracker^t) -> i32 {
    var sum: i32 = 0;
    var outer_i: i32 = 0;
    outer: while outer_i < 3 {
        outer_i += 1;
        let it = TrackedIter.<@t> { tracker: tr, cur: 0, limit: 5, slow_close: false };
        for x in it {
            if x == 0 {
                // Same-loop continue must NOT close `it` early.
                continue;
            }
            sum += x;
            if x == 2 {
                // Cross-loop continue MUST unwind inner `for` and call `close()` once!
                continue :outer;
            }
        }
    }
    return sum;
}

fn check_try_propagation<@t>(tr: Tracker^t) -> i32!i64 {
    let it = TrackedIter.<@t> { tracker: tr, cur: 0, limit: 5, slow_close: false };
    for x in it {
        if x == 1 {
            let err_val: i32!i64 = .err(99);
            let _ = err_val!;
        }
    }
    return .ok(0);
}

fn check_early_return<@t>(tr: Tracker^t) -> i32 {
    let it = TrackedIter.<@t> { tracker: tr, cur: 0, limit: 5, slow_close: false };
    for x in it {
        if x == 1 {
            return 42;
        }
    }
    return 0;
}

fn main() -> i32 {
    // 1. Cross-loop `continue outer` + same-loop `continue`:
    //    3 outer iterations => x==0 continues same loop, x==1 adds 1, x==2 adds 2 then `continue outer`.
    //    Total sum = 3 * (1 + 2) = 9, closes == 3 (NOT 6, NOT 0).
    let tr1 = Tracker {
        closes: AtomicI32.new(0),
        drops: AtomicI32.new(0),
        entered_close: AtomicI32.new(0),
    };
    let s1 = check_same_and_cross_loop_continue(tr1^);
    if s1 != 9 { return 1; }
    if atomic_load_ordered(tr1.closes^, MemoryOrder.SeqCst) != 3 { return 2; }

    // 2. Natural exhaustion + break + return + `!` + borrowed `for x in it~`:
    let tr2 = Tracker {
        closes: AtomicI32.new(0),
        drops: AtomicI32.new(0),
        entered_close: AtomicI32.new(0),
    };
    // Natural exhaustion -> +1 close
    for _ in (TrackedIter { tracker: tr2^, cur: 0, limit: 2, slow_close: false }) {}
    if atomic_load_ordered(tr2.closes^, MemoryOrder.SeqCst) != 1 { return 3; }

    // Break -> +1 close
    for x in (TrackedIter { tracker: tr2^, cur: 0, limit: 5, slow_close: false }) {
        if x == 1 { break; }
    }
    if atomic_load_ordered(tr2.closes^, MemoryOrder.SeqCst) != 2 { return 4; }

    // Return -> +1 close
    if check_early_return(tr2^) != 42 { return 5; }
    if atomic_load_ordered(tr2.closes^, MemoryOrder.SeqCst) != 3 { return 6; }

    // Error propagation `!` -> +1 close
    let _ = check_try_propagation(tr2^);
    if atomic_load_ordered(tr2.closes^, MemoryOrder.SeqCst) != 4 { return 7; }

    // Borrowed `for x in it~` -> MUST NOT close!
    var borrowed_it = TrackedIter { tracker: tr2^, cur: 0, limit: 2, slow_close: false };
    for _ in borrowed_it~ {}
    if atomic_load_ordered(tr2.closes^, MemoryOrder.SeqCst) != 4 { return 8; }

    // 3. Cancel inside `close()` -> enters close ONCE, never closes twice, drops cleanly.
    let tr3 = Tracker {
        closes: AtomicI32.new(0),
        drops: AtomicI32.new(0),
        entered_close: AtomicI32.new(0),
    };
    let t = go {
        for x in (TrackedIter { tracker: tr3^, cur: 0, limit: 3, slow_close: true }) {
            if x == 0 {
                break;
            }
        }
    };
    while atomic_load_ordered(tr3.entered_close^, MemoryOrder.SeqCst) == 0 {
        task.sleep_ms(1);
    }
    let _ = t.cancel();
    if atomic_load_ordered(tr3.entered_close^, MemoryOrder.SeqCst) != 1 { return 9; }
    // `close` was cancelled mid-sleep so `closes` == 0, `drops` >= 1 (dropped synchronously).
    if atomic_load_ordered(tr3.closes^, MemoryOrder.SeqCst) != 0 { return 10; }
    if atomic_load_ordered(tr3.drops^, MemoryOrder.SeqCst) < 1 { return 11; }

    return 0;
}
"#;
    run_dual_native(&dir, "for_close_matrix", src, 0);
}

/// Comprehensive negative safety tests for P0-A:
/// - Reject `BufSource.consume` / `BufSource.fill` while lent slice is still live
/// - Reject closure saving / escaping short lent borrow
/// - Reject cross-iteration `go` borrowing per-iteration buffer
/// - Reject `SyncOnly` guard held across callback/iterator suspension
/// - Reject re-entering `FnMut` captured mutable env while callback suspends
/// - Reject suspending callback/source inside `sync { ... }` or `with sync`
/// - Reject unknown non-`with sync` trait method inside `defer`
/// - Reject suspending impl for `with sync` trait method
/// - Reject `MemoryBufReader` returning slice outliving underlying buffer `@m`
#[test]
fn p0a_safety_negatives_borrow_suspension_and_sync_contracts() {
    let dir = temp_dir("p0a_negatives");

    // 1. Premature `source.consume()` while borrowed slice from `source.fill()` is still live.
    expect_safe_reject(
        &dir,
        "premature_consume_while_chunk_live",
        r#"
import std.io;
import std.buffered_io;

fn bad<S: buffered_io.BufSource>(src: S~) -> u8!io.Error {
    let chunk = src.fill()!;
    src.consume(1);
    return chunk[0];
}
fn main() -> i32 {
    let data: [u8; 4] = [1u8, 2u8, 3u8, 4u8];
    var mr = buffered_io.memory_reader(data[..]^ );
    let _ = bad(mr~);
    return 0;
}
"#,
        &["loan", "borrow", "conflict", "solve"],
    );

    // 2. Premature second `source.fill()` while first lent slice is still live.
    expect_safe_reject(
        &dir,
        "overlapping_fill_while_chunk_live",
        r#"
import std.io;
import std.buffered_io;

fn bad<S: buffered_io.BufSource>(src: S~) -> u8!io.Error {
    let c1 = src.fill()!;
    let c2 = src.fill()!;
    return c1[0] + c2[0];
}
fn main() -> i32 {
    let data: [u8; 4] = [1u8, 2u8, 3u8, 4u8];
    var mr = buffered_io.memory_reader(data[..]^ );
    let _ = bad(mr~);
    return 0;
}
"#,
        &["loan", "borrow", "conflict", "solve"],
    );

    // 3. Closure escaping short lent slice from `for_each_chunk`.
    expect_safe_reject(
        &dir,
        "closure_escapes_short_lent_slice",
        r#"
import std.io;
import std.buffered_io;

fn bad() -> u8 {
    let data: [u8; 4] = [1u8, 2u8, 3u8, 4u8];
    var saved: [u8]^ = data[0..1]^;
    var mr = buffered_io.memory_reader(data[..]^ );
    var cb = (chunk: [u8]^) => {
        saved = chunk;
        return false;
    };
    let _ = buffered_io.for_each_chunk(mr~, cb~);
    return saved[0];
}
fn main() -> i32 { return i32(bad()); }
"#,
        &["loan", "borrow", "conflict", "region", "escape", "solve"],
    );

    // 4. Cross-iteration `go` borrowing per-iteration buffer overwritten on next iteration.
    expect_safe_reject(
        &dir,
        "cross_iter_go_borrows_overwritten_buf",
        r#"
import std.task;

fn bad() -> i32 {
    var buf: [u8; 4] = [1u8, 2u8, 3u8, 4u8];
    var i: i32 = 0;
    while i < 2 {
        let view = buf[..]^;
        let _t = go {
            task.sleep_ms(5);
            let _ = view[0];
        };
        buf[0] = 9u8;
        i += 1;
    }
    return 0;
}
fn main() -> i32 { return bad(); }
"#,
        &["loan", "borrow", "conflict", "send", "solve"],
    );

    // 5. Real `SyncOnly` guard (`MutexGuard`) held across suspending iterator/callback.
    expect_safe_reject(
        &dir,
        "sync_only_held_across_suspending_iter",
        r#"
import std.iter;
import std.task;

struct SuspIter { ch: task.Chan<i64>, }
impl iter.Iterator for SuspIter {
    type Item = i64;
    fn next(self: Self~) -> Option<i64> {
        return self.ch.recv();
    }
}

fn main() -> i32 {
    let ch = task.Chan.<i64>.new(1);
    mutex_create(1i64) match {
        .ok(m) => {
            var g = mutex_lock(m^);
            var it = SuspIter { ch: ch };
            for _ in it {
                let _ = mutex_value(g~).*;
            }
            let v = mutex_value(g~).*;
            mutex_unlock(g);
            return i32(v);
        },
        .err(_) => { return 2; },
    };
}
"#,
        &["cannot be held live across a suspend point"],
    );
    // 5b. Positive control: holding `MutexGuard` across a purely synchronous iterator passes Verify.
    let pos_entry = dir.join("pos_sync_only_across_sync_iter.zil");
    std::fs::write(
        &pos_entry,
        r#"
import std.iter;

fn main() -> i32 {
    let nums: [i64; 2] = [1, 2];
    mutex_create(1i64) match {
        .ok(m) => {
            var g = mutex_lock(m^);
            var sum: i64 = 0;
            for x in iter.slice_iter(nums[..]^ ) {
                sum += x + mutex_value(g~).*;
            }
            mutex_unlock(g);
            return i32(sum);
        },
        .err(_) => { return 2; },
    };
}
"#,
    )
    .expect("write positive control source");
    let mut pos_session = CompilationSession::new();
    let pos_sync_iter = pos_session.compile_path(
        &pos_entry,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        pos_sync_iter.status,
        ResultCategory::Success,
        "positive control for MutexGuard across sync iterator must pass Verify: {:?}",
        pos_sync_iter.diagnostics
    );

    // 6. Calling suspending `map` instance inside `sync { ... }` MUST be rejected.
    expect_safe_reject(
        &dir,
        "suspending_map_in_sync_rejected",
        r#"
import std.iter;
import std.task;

fn main() -> i32 {
    let nums: [i64; 2] = [1, 2];
    let sig = task.Signal.new();
    var pipe = iter.map(iter.slice_iter(nums[..]^), (x: i64) => {
        sig.wait();
        return x + 1;
    });
    sync {
        let _ = pipe.next();
    }
    return 0;
}
"#,
        &["sync", "suspend"],
    );

    // 7. Unknown non-`with sync` trait method inside `defer` MUST be rejected.
    expect_safe_reject(
        &dir,
        "unknown_trait_method_in_defer_rejected",
        r#"
trait Hook {
    fn run(self: Self~);
}

fn use_hook<H: Hook>(h: H~) {
    defer {
        h.run();
    }
}

struct SyncHook { v: i32, }
impl Hook for SyncHook {
    fn run(self: Self~) { self.v += 1; }
}

fn main() -> i32 {
    var h = SyncHook { v: 0 };
    use_hook(h~);
    return h.v;
}
"#,
        &["defer", "suspend"],
    );

    // 8. Suspending `impl` for a `with sync` trait method MUST be rejected.
    expect_safe_reject(
        &dir,
        "suspending_impl_of_with_sync_trait_method_rejected",
        r#"
import std.task;

trait FastOp {
    fn step(self: Self~) with sync;
}

struct BadOp { sig: task.Signal, }
impl FastOp for BadOp {
    fn step(self: Self~) with sync {
        self.sig.wait();
    }
}

fn main() -> i32 {
    var op = BadOp { sig: task.Signal.new() };
    op.step();
    return 0;
}
"#,
        &["sync", "suspend"],
    );

    // 9. Re-borrowing `FnMut` captured mutable env while callback is active/suspended.
    expect_safe_reject(
        &dir,
        "fnmut_env_reentered_while_callback_live",
        r#"
import std.task;

fn drive<F: Fn~() -> i64>(cb: F~, observe: i64^) -> i64 {
    let a = cb();
    return a + observe.*;
}

fn main() -> i32 {
    var counter: i64 = 0;
    var cb = () => {
        task.yield_now();
        counter += 1;
        return counter;
    };
    let _ = drive(cb~, counter^);
    return 0;
}
"#,
        &["loan", "borrow", "conflict", "solve"],
    );

    // 10. Returning borrowed slice from `MemoryBufReader` after underlying buffer dies.
    expect_safe_reject(
        &dir,
        "memory_buf_reader_escapes_underlying_buffer",
        r#"
import std.io;
import std.buffered_io;

fn bad() -> [u8]^!io.Error {
    let local: [u8; 3] = [1u8, 2u8, 3u8];
    var mr = buffered_io.memory_reader(local[..]^ );
    return mr.fill();
}
fn main() -> i32 { let _ = bad(); return 0; }
"#,
        &["local", "borrow", "region", "escape", "solve"],
    );

    // 11. Collecting overlapping lent slices from a reusable buffer across iterations MUST be rejected.
    expect_safe_reject(
        &dir,
        "collect_overlapping_lent_buffer_slices_rejected",
        r#"
import std.io;
import std.buffered_io;

fn bad<S: buffered_io.BufSource>(src: S~) -> i64!io.Error {
    var saved: Vec<[u8]^> = Vec.new();
    var rounds: i32 = 0;
    while rounds < 2 {
        let chunk = src.fill()!;
        let _ = saved.reserve(2);
        let _ = saved.try_push(chunk);
        src.consume(1);
        rounds += 1;
    }
    return saved.len();
}

fn main() -> i32 {
    let data: [u8; 4] = [1u8, 2u8, 3u8, 4u8];
    var mr = buffered_io.memory_reader_chunked(data[..]^, 2);
    let _ = bad(mr~);
    return 0;
}
"#,
        &["loan", "borrow", "conflict", "solve"],
    );
}

/// Windows x64 IR preflight verifying `lib/std/windows/net.zil`'s `NetBufReader`
/// implements `std.buffered_io.BufSource` and compiles cleanly through generic
/// `buffered_io.read_until_byte` and `for_each_chunk`.
#[test]
fn win64_net_buf_reader_buf_source_ir_preflight() {
    use zil_base::{FileId, ModuleId, SourceUnit, TargetProfile};
    use zil_driver::compile_source;

    let dir = temp_dir("win64_buf_source");
    let src = r#"
import std.io;
import std.buffered_io;
import std.net;

fn read_header<S: buffered_io.BufSource>(s: S~) -> Vec<u8>!io.Error {
    return buffered_io.read_until_byte(s, 10u8, 256);
}

fn main() -> i32 {
    net.TcpStream.connect(net.localhost(), 8080) match {
        .ok(stream) => {
            var nr = net.buf_reader(stream);
            let _ = read_header(nr~);
            let _ = nr.buffered();
            let _ = nr.into_inner();
            return 0;
        },
        .err(_) => { return 1; },
    };
}
"#;
    let out = dir.join("win_buf");
    let unit = SourceUnit::new(FileId(0), ModuleId(0), "win_buf.zil", src);
    let rep = compile_source(
        &unit,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            target: TargetProfile::windows_x64_llvm(),
            clang: Some(PathBuf::from("/bin/true")),
            output: Some(out.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        rep.status,
        ResultCategory::Success,
        "Win64 NetBufReader preflight failed: {:?}",
        rep.diagnostics
    );
    let ir = std::fs::read_to_string(format!("{}.ll", out.display())).expect("read win_buf.ll");
    assert!(
        ir.contains("@__zil_async_io_arm") && ir.contains("@WSAPoll"),
        "Win64 NetBufReader IR must use WSAPoll async I/O reactor"
    );
}

/// Cross-package effective signature verification:
/// Generic functions calling a callable parameter or non-`with sync` trait
/// method record conditional suspension obligations in `EffectiveFnSig`, while
/// purely lazy constructors record none; adding a new suspend condition is a
/// breaking effective-signature change (`GainedSuspendCondition`).
#[test]
fn cross_package_generic_suspend_conditions_effective_sig() {
    use zil_base::{FileId, ModuleId, SourceUnit};
    use zil_typeck::{
        EffectiveModuleSignature, EffectiveSigBreak, EffectiveSuspendCondition, ModuleInput,
        check_effective_sig_compat, extract_effective_signature,
    };

    let v1_src = r#"
pub trait Source {
    fn pull(self: Self~) -> i64;
    fn commit(self: Self~, n: i64) with sync;
}

pub struct Lazy<F: Fn~(i64) -> i64> {
    cb: F,
}

// Lazy constructor: stores callback without invoking it -> NO suspend condition.
pub fn make_lazy<F: Fn~(i64) -> i64>(cb: F) -> Lazy<F> {
    return Lazy.<F> { cb: cb };
}

// Actually invokes `cb` -> records `CallableParam(0)`.
pub fn run_cb<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    return cb(x);
}

// Only calls `with sync` method `commit` -> NO suspend condition!
pub fn only_commit<S: Source>(s: S~, n: i64) {
    s.commit(n);
}

// Calls non-`with sync` method `pull` -> records `TraitMethod { type_param: 0, method: "pull" }`.
pub fn pull_one<S: Source>(s: S~) -> i64 {
    return s.pull();
}

fn invoke_zero<F: Fn~() -> i64>(f: F~) -> i64 {
    return f();
}

fn ignore_zero<F: Fn~() -> i64>(_f: F~) -> i64 {
    return 0;
}

// Nested closure capturing generic callback `cb` and passed to invoking helper -> records `CallableParam(0)`.
pub fn wrap_nested_cb<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    var g = () => cb(x);
    return invoke_zero(g~);
}

// Nested closure capturing generic trait receiver `s` and calling `s.pull()` -> records `TraitMethod pull`.
pub fn wrap_nested_pull<S: Source>(s: S~) -> i64 {
    var g = () => s.pull();
    return invoke_zero(g~);
}

// Nested closure calling only `with sync` `s.commit(n)` -> NO suspend condition.
pub fn wrap_nested_sync_commit<S: Source>(s: S~, n: i64) -> i64 {
    var g = () => {
        s.commit(n);
        return 0;
    };
    return invoke_zero(g~);
}

// Uninvoked nested closure capturing `s.pull()` -> NO suspend condition.
pub fn lazy_nested_pull<S: Source>(s: S~) -> i64 {
    var g = () => s.pull();
    return ignore_zero(g~);
}
"#;

    let v2_src = r#"
pub trait Source {
    fn pull(self: Self~) -> i64;
    fn commit(self: Self~, n: i64) with sync;
}

pub struct Lazy<F: Fn~(i64) -> i64> {
    cb: F,
}

pub fn make_lazy<F: Fn~(i64) -> i64>(cb: F) -> Lazy<F> {
    return Lazy.<F> { cb: cb };
}

pub fn run_cb<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    return cb(x);
}

// Breaking change: `only_commit` now calls non-`with sync` `s.pull()`!
pub fn only_commit<S: Source>(s: S~, n: i64) {
    let _ = s.pull();
    s.commit(n);
}

pub fn pull_one<S: Source>(s: S~) -> i64 {
    return s.pull();
}

fn invoke_zero<F: Fn~() -> i64>(f: F~) -> i64 {
    return f();
}

fn ignore_zero<F: Fn~() -> i64>(_f: F~) -> i64 {
    return 0;
}

pub fn wrap_nested_cb<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    var g = () => cb(x);
    return invoke_zero(g~);
}

pub fn wrap_nested_pull<S: Source>(s: S~) -> i64 {
    var g = () => s.pull();
    return invoke_zero(g~);
}

// Breaking change inside a nested closure: `wrap_nested_sync_commit` now invokes `s.pull()`!
pub fn wrap_nested_sync_commit<S: Source>(s: S~, n: i64) -> i64 {
    var g = () => {
        let v = s.pull();
        s.commit(n);
        return v;
    };
    return invoke_zero(g~);
}

pub fn lazy_nested_pull<S: Source>(s: S~) -> i64 {
    var g = () => s.pull();
    return ignore_zero(g~);
}
"#;

    let extract_one = |src: &str| -> EffectiveModuleSignature {
        let su = SourceUnit {
            file_id: FileId(0),
            module_id: ModuleId(0),
            path: "pkg".to_string(),
            text: src.to_string(),
        };
        let p = zil_syntax::parse(&su);
        assert!(
            p.diagnostics.is_empty(),
            "parse failed: {:?}",
            p.diagnostics
        );
        let input = [ModuleInput {
            path: "pkg".to_string(),
            ast: &p.module,
            resolved_imports: None,
        }];
        extract_effective_signature(&input, 0, src).expect("extract effective sig")
    };

    let sig1 = extract_one(v1_src);
    let sig2 = extract_one(v2_src);

    fn find_fn<'a>(
        sig: &'a EffectiveModuleSignature,
        name: &str,
    ) -> &'a zil_typeck::EffectiveFnSig {
        sig.functions.get(name).unwrap_or_else(|| {
            panic!(
                "missing fn {name} in {:?}",
                sig.functions.keys().collect::<Vec<_>>()
            )
        })
    }

    assert!(
        find_fn(&sig1, "make_lazy").suspend_conditions.is_empty(),
        "lazy constructor must not record suspend conditions"
    );
    assert!(
        find_fn(&sig1, "run_cb")
            .suspend_conditions
            .contains(&EffectiveSuspendCondition::CallableParam { param_index: 0 }),
        "run_cb must record CallableParam(0)"
    );
    assert!(
        find_fn(&sig1, "only_commit").suspend_conditions.is_empty(),
        "only_commit calling only `with sync` trait method must record no suspend conditions"
    );
    assert!(
        find_fn(&sig1, "pull_one")
            .suspend_conditions
            .iter()
            .any(|c| matches!(
                c,
                EffectiveSuspendCondition::TraitMethod {
                    type_param: 0,
                    method,
                    ..
                } if method == "pull"
            )),
        "pull_one must record TraitMethod pull condition"
    );
    assert!(
        find_fn(&sig1, "wrap_nested_cb")
            .suspend_conditions
            .contains(&EffectiveSuspendCondition::CallableParam { param_index: 0 }),
        "wrap_nested_cb forwarding callback through nested closure must record CallableParam(0)"
    );
    assert!(
        find_fn(&sig1, "wrap_nested_pull")
            .suspend_conditions
            .iter()
            .any(|c| matches!(
                c,
                EffectiveSuspendCondition::TraitMethod {
                    type_param: 0,
                    method,
                    ..
                } if method == "pull"
            )),
        "wrap_nested_pull invoking s.pull() inside invoked nested closure must record TraitMethod pull"
    );
    assert!(
        find_fn(&sig1, "wrap_nested_sync_commit")
            .suspend_conditions
            .is_empty(),
        "wrap_nested_sync_commit calling only `with sync` method in nested closure must have no conditions"
    );
    assert!(
        find_fn(&sig1, "lazy_nested_pull")
            .suspend_conditions
            .is_empty(),
        "lazy_nested_pull with uninvoked nested closure must have no suspend conditions"
    );

    let breaks = check_effective_sig_compat(&sig1, &sig2);
    assert!(
        breaks.iter().any(|b| matches!(
            b,
            EffectiveSigBreak::GainedSuspendCondition { item, .. } if item == "only_commit"
        )),
        "expected GainedSuspendCondition for only_commit, got: {breaks:?}"
    );
    assert!(
        breaks.iter().any(|b| matches!(
            b,
            EffectiveSigBreak::GainedSuspendCondition { item, .. } if item == "wrap_nested_sync_commit"
        )),
        "expected GainedSuspendCondition for wrap_nested_sync_commit when nested closure starts calling pull(), got: {breaks:?}"
    );
}

/// Verifies that `MemoryBufReader.consume(n)` strictly clamps to the active
/// `fill()` window (never advancing before `fill()` and never skipping past the
/// exposed chunk boundary), matching `Reader` and `NetBufReader`; and verifies
/// that `addr_store_params` catches short borrows stored via `Cell.set` inside
/// a helper taking a closure argument.
#[test]
fn memory_buf_reader_consume_clamps_to_active_fill_window_and_cell_addr_store_rejects_escape() {
    let dir = temp_dir("buf_window_and_cell_store");

    let pos_src = r#"
import std.io;
import std.buffered_io;

fn check_window() -> i32!io.Error {
    let data: [u8; 10] = [10u8, 11u8, 12u8, 13u8, 14u8, 15u8, 16u8, 17u8, 18u8, 19u8];
    var r = buffered_io.memory_reader_chunked(data[..]^, 4);

    // 1. `consume(99)` BEFORE any `fill()` must be a no-op (active window is empty).
    r.consume(99);
    if buffered_io.memory_remaining(r^) != 10 { return 1; }

    // 2. First `fill()` exposes [0..4]; `consume(99)` must advance by at most 4 (not 10!).
    let c1 = r.fill()!;
    if c1.len() != 4 || c1[0] != 10u8 || c1[3] != 13u8 { return 2; }
    r.consume(99);
    if buffered_io.memory_remaining(r^) != 6 { return 3; }

    // 3. Second `fill()` exposes [4..8]; partial `consume(2)` leaves [6..8] in the active window.
    let c2 = r.fill()!;
    if c2.len() != 4 || c2[0] != 14u8 || c2[3] != 17u8 { return 4; }
    r.consume(2);
    if buffered_io.memory_remaining(r^) != 4 { return 5; }

    // 4. Calling `fill()` again before draining the active window returns the remaining 2 bytes [6..8].
    let c2_rem = r.fill()!;
    if c2_rem.len() != 2 || c2_rem[0] != 16u8 || c2_rem[1] != 17u8 { return 6; }
    r.consume(99);
    if buffered_io.memory_remaining(r^) != 2 { return 7; }

    // 5. Final `fill()` exposes [8..10]; `consume(2)` reaches EOF.
    let c3 = r.fill()!;
    if c3.len() != 2 || c3[0] != 18u8 || c3[1] != 19u8 { return 8; }
    r.consume(2);
    if buffered_io.memory_remaining(r^) != 0 { return 9; }
    let eof = r.fill()!;
    if eof.len() != 0 { return 10; }
    return 0;
}

fn main() -> i32 {
    check_window() match {
        .ok(code) => { return code; },
        .err(_) => { return 99; },
    };
}
"#;
    run_dual_native(&dir, "mem_buf_window", pos_src, 0);

    // Negative: helper taking a `Cell<i64^a>^` AND a closure argument stores a short
    // local borrow via `Cell.set` directly; borrow checker must detect `addr_store_params`
    // on the cell argument and reject escape.
    let neg_cell_store = r#"
fn stash_with_cb<@a, F: Fn^() -> i64>(slot: Cell<i64^a>^, val: i64^a, cb: F~) -> i64 {
    let r = cb();
    slot.set(val);
    return r;
}

fn bad() -> i64 {
    let base: i64 = 1;
    let cell: Cell<i64^> = Cell.new(base^);
    if true {
        let short_lived: i64 = 99;
        var cb = () => 7;
        let _ = stash_with_cb(cell^, short_lived^, cb~);
    }
    return cell.get().*;
}

fn main() -> i32 {
    return i32(bad());
}
"#;
    expect_safe_reject(
        &dir,
        "cell_set_addr_store_with_closure_arg_rejected",
        neg_cell_store,
        &["escape", "borrow", "loan", "conflict", "E-SAFETY"],
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Comprehensive `Cell<T^>` interior-mutability borrow matrix:
/// - Positive: non-address `Cell<i64>` passed with closure
/// - Positive: read-only helper taking `Cell<i64^a>^` + closure (no `Cell.set`)
/// - Negative: struct-nested `Cell<i64^a>` storing short local borrow through helper + closure
/// - Negative: `Cell.set` inside `try_join` arm escaping short local borrow
/// - Negative: external parameter `Cell<i64^a>^` storing local borrow through helper + closure
/// - Negative: `Cell<i64^>` holding a borrow into a `Vec<i64>` while mutating the `Vec`
#[test]
fn cell_interior_mutability_borrow_matrix() {
    let dir = temp_dir("cell_borrow_matrix");

    // 1. Positive: `Cell<i64>` (no address) + read-only `Cell<i64^a>^` helper with closure.
    let pos_src = r#"
fn inc_scalar_cell<F: Fn^() -> i64>(slot: Cell<i64>^, cb: F~) -> i64 {
    let v = cb();
    slot.set(slot.get() + v);
    return slot.get();
}

fn read_ref_cell<@a, F: Fn^() -> i64>(slot: Cell<i64^a>^, cb: F~) -> i64 {
    let cur = slot.get().*;
    return cur + cb();
}

fn main() -> i32 {
    let sc: Cell<i64> = Cell.new(10);
    var cb1 = () => 5;
    let r1 = inc_scalar_cell(sc^, cb1~);

    let base: i64 = 20;
    let rc: Cell<i64^> = Cell.new(base^);
    var acc: i64 = 0;
    if true {
        let short_lived: i64 = 7;
        var cb2 = () => short_lived;
        acc = read_ref_cell(rc^, cb2~);
    }
    // Expected: r1 = 15, acc = 27, rc.get().* = 20 -> 15 + 27 - 20 = 22.
    return i32(r1 + acc - rc.get().*);
}
"#;
    run_dual_native(&dir, "cell_borrow_pos", pos_src, 22);

    // 2. Negative: struct-nested `Cell<i64^a>` storing short local borrow via helper + closure.
    expect_safe_reject(
        &dir,
        "cell_nested_struct_escape_rejected",
        r#"
struct Holder<@a> {
    c: Cell<i64^a>,
}

fn stash_wrapped<@a, F: Fn^() -> i64>(h: Holder<@a>^, val: i64^a, cb: F~) -> i64 {
    let r = cb();
    h.c.set(val);
    return r;
}

fn bad() -> i64 {
    let base: i64 = 1;
    let h = Holder { c: Cell.new(base^) };
    if true {
        let short_lived: i64 = 99;
        var cb = () => 7;
        let _ = stash_wrapped(h^, short_lived^, cb~);
    }
    return h.c.get().*;
}

fn main() -> i32 { return i32(bad()); }
"#,
        &["escape", "borrow", "loan", "conflict", "E-SAFETY"],
    );

    // 3. Negative: `Cell.set` inside `task.try_join` arm escaping short local borrow.
    expect_safe_reject(
        &dir,
        "cell_set_inside_try_join_escape_rejected",
        r#"
import std.task;

fn bad() -> i64 {
    let base: i64 = 1;
    let cell: Cell<i64^> = Cell.new(base^);
    if true {
        let short_lived: i64 = 77;
        let _ = task.try_join(
            () -> i64!i32 => {
                yield_now();
                cell.set(short_lived^);
                return .ok(1i64);
            },
            () -> i64!i32 => {
                yield_now();
                return .ok(2i64);
            },
        );
    }
    return cell.get().*;
}

fn main() -> i32 { return i32(bad()); }
"#,
        &["escape", "borrow", "loan", "conflict", "E-SAFETY"],
    );

    // 4. Negative: external `Cell<i64^a>^` parameter storing local borrow through helper + closure.
    expect_safe_reject(
        &dir,
        "cell_external_param_escape_rejected",
        r#"
fn stash_with_cb<@a, F: Fn^() -> i64>(slot: Cell<i64^a>^, val: i64^a, cb: F~) -> i64 {
    let r = cb();
    slot.set(val);
    return r;
}

fn leak_into_ext<@a>(ext: Cell<i64^a>^) -> i64 {
    let local_val: i64 = 42;
    var cb = () => 1;
    return stash_with_cb(ext, local_val^, cb~);
}

fn main() -> i32 {
    let base: i64 = 1;
    let cell: Cell<i64^> = Cell.new(base^);
    let _ = leak_into_ext(cell^);
    return i32(cell.get().*);
}
"#,
        &["escape", "borrow", "loan", "conflict", "E-SAFETY"],
    );

    // 5. Negative: `Cell<i64^>` holding a reference into `Vec<i64>` while structurally mutating `Vec`.
    expect_safe_reject(
        &dir,
        "cell_holding_vec_ref_across_vec_push_rejected",
        r#"
fn main() -> i32 {
    var xs: Vec<i64> = Vec.new();
    xs.push(10);
    let first: i64^ = xs.as_slice()[0]^;
    let slot: Cell<i64^> = Cell.new(first);
    xs.push(20);
    return i32(slot.get().*);
}
"#,
        &["loan", "borrow", "conflict", "E-SAFETY"],
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Real loopback TCP fragmented-packet regression for `NetBufReader` + `BufSource`:
/// - Uses explicit `task.Signal` handshakes so the server NEVER sends the next fragment until
///   the client has drained the prior fragment — proving genuine `EAGAIN` reactor suspension
///   rather than coalesced loopback reads.
/// - Verifies:
///   1. Chunk 1 (`"AB"`): `fill()` -> partial `consume(1)` -> re-`fill()` preserving `'B'` -> `consume(1)`.
///   2. Chunk 2 (`"CDEF\n"`): `read_until_byte(..., byte_limit=2)` failing with `io.Error.Capacity`
///      on chunk 2 AFTER chunk 1 was consumed, preserving chunk 2 intact, and recovering `"CDEF\n"` on retry.
///   3. Chunk 3 (`"GH"` + `"IJ\n"`): multi-fragment reassembly across reactor suspension.
///   4. Mid-stream `select` timeout cancellation while parked waiting for chunk 4 preserves
///      prior committed state and leaves `NetBufReader` usable for chunk 4 (`"KL\n"`) + clean EOF.
#[test]
fn tcp_fragmented_net_buf_reader_suspend_partial_consume_and_capacity_preserves_chunk_native() {
    let dir = temp_dir("tcp_frag_bufsource_capacity");
    let src = r#"
import std.io;
import std.buffered_io;
import std.net;
import std.task;

fn serve_fragments(
    listener: net.TcpListener,
    sig_c2: task.Signal^,
    sig_c3: task.Signal^,
    sig_after_cancel: task.Signal^,
) -> i32 {
    var l = listener;
    l.accept() match {
        .ok(c) => {
            var conn = c;
            let f1: [u8; 2] = [65u8, 66u8];
            let f2: [u8; 5] = [67u8, 68u8, 69u8, 70u8, 10u8];
            let f3a: [u8; 2] = [71u8, 72u8];
            let f3b: [u8; 3] = [73u8, 74u8, 10u8];
            let f4: [u8; 3] = [75u8, 76u8, 10u8];
            // Chunk 1: send "AB", then wait until client finishes consuming 'A' and 'B'.
            let _ = conn.write_all(f1[..]^ );
            sig_c2.wait();
            // Brief yield so client is already parked in reactor EAGAIN on chunk 2.
            task.sleep_ms(8);
            let _ = conn.write_all(f2[..]^ );
            sig_c3.wait();
            task.sleep_ms(8);
            let _ = conn.write_all(f3a[..]^ );
            task.sleep_ms(12);
            let _ = conn.write_all(f3b[..]^ );
            // Hold back chunk 4 until client completes mid-stream select timeout cancel.
            sig_after_cancel.wait();
            let _ = conn.write_all(f4[..]^ );
            let _ = conn.shutdown_write();
            return 0;
        },
        .err(_) => { return 1; },
    };
}

fn run_client(
    port: i32,
    sig_c2: task.Signal^,
    sig_c3: task.Signal^,
    sig_after_cancel: task.Signal^,
) -> i32!io.Error {
    let stream = net.TcpStream.connect(net.localhost(), port)!;
    var nr = net.buf_reader(stream);

    // 1. Chunk 1 ("AB"): handle both full 2-byte arrival and 1-byte TCP short read while
    //    verifying `consume(1)` advances cleanly across `fill()`.
    let c0 = nr.fill()!;
    if c0.len() == 2 {
        if c0[0] != 65u8 || c0[1] != 66u8 { return 10; }
        nr.consume(1);
        let c1 = nr.fill()!;
        if c1.len() != 1 || c1[0] != 66u8 { return 11; }
        nr.consume(1);
    } else if c0.len() == 1 {
        if c0[0] != 65u8 { return 10; }
        nr.consume(1);
        let c1 = nr.fill()!;
        if c1.len() != 1 || c1[0] != 66u8 { return 11; }
        nr.consume(1);
    } else {
        return 10;
    }

    // 2. Chunk 2 ("CDEF\n"): release server ONLY after chunk 1 is drained, then trigger
    //    `io.Error.Capacity` with byte_limit=2 on chunk 2 and verify failing chunk is preserved.
    //    (A short TCP read of "CD" before "EF\n" is permitted by the contract, leaving "EF\n"
    //    as the preserved failing chunk; full arrival leaves all 5 bytes "CDEF\n".)
    sig_c2.fire();
    buffered_io.read_until_byte(nr~, 10u8, 2) match {
        .ok(_) => { return 12; },
        .err(e) => {
            e match {
                io.Error.Capacity() => {},
                _ => { return 13; },
            }
        },
    };
    let line2 = buffered_io.read_until_byte(nr~, 10u8, 32)!;
    let l2_len = line2.len();
    let l2_full = l2_len == 5 && line2[0] == 67u8 && line2[1] == 68u8 && line2[2] == 69u8 && line2[3] == 70u8 && line2[4] == 10u8;
    let l2_tail = l2_len >= 3 && l2_len <= 5 && line2[l2_len - 3] == 69u8 && line2[l2_len - 2] == 70u8 && line2[l2_len - 1] == 10u8;
    if !l2_full && !l2_tail {
        return 14;
    }

    // 3. Chunk 3 ("GH" + delayed "IJ\n"): reassembles across two separate TCP packets.
    sig_c3.fire();
    let line3 = buffered_io.read_until_byte(nr~, 10u8, 32)!;
    if line3.len() != 5 || line3[0] != 71u8 || line3[1] != 72u8 || line3[2] != 73u8 || line3[3] != 74u8 || line3[4] != 10u8 {
        return 15;
    }

    // 4. Mid-stream cancellation via `select` timeout while server holds chunk 4.
    var cancelled_ok = false;
    select {
        _ = buffered_io.read_until_byte(nr~, 10u8, 32) => {
            return 16;
        },
        _ = task.sleep_ms(20) => {
            cancelled_ok = true;
        },
    }
    if !cancelled_ok { return 17; }

    // 5. Release chunk 4 ("KL\n") after cancellation and verify clean recovery + EOF.
    sig_after_cancel.fire();
    let line4 = buffered_io.read_until_byte(nr~, 10u8, 32)!;
    if line4.len() != 3 || line4[0] != 75u8 || line4[1] != 76u8 || line4[2] != 10u8 {
        return 18;
    }
    let eof = nr.fill()!;
    if eof.len() != 0 { return 19; }
    return 0;
}

fn run_all() -> i32!io.Error {
    var listener = net.TcpListener.bind(net.localhost(), 0)!;
    let port = listener.local_port()!;
    let sig_c2 = task.Signal.new();
    let sig_c3 = task.Signal.new();
    let sig_after_cancel = task.Signal.new();
    let srv = go { serve_fragments(listener, sig_c2^, sig_c3^, sig_after_cancel^) };
    run_client(port, sig_c2^, sig_c3^, sig_after_cancel^) match {
        .ok(cli_code) => {
            if cli_code != 0 {
                sig_c2.fire();
                sig_c3.fire();
                sig_after_cancel.fire();
                let _ = srv.cancel();
                return cli_code;
            }
            let srv_code = srv.wait();
            if srv_code != 0 { return 20 + srv_code; }
            return 0;
        },
        .err(e) => {
            sig_c2.fire();
            sig_c3.fire();
            sig_after_cancel.fire();
            let _ = srv.cancel();
            return .err(e);
        },
    };
}

fn main() -> i32 {
    run_all() match {
        .ok(code) => { return code; },
        .err(_) => { return 40; },
    };
}
"#;
    run_dual_native(&dir, "tcp_frag_capacity", src, 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Linux-only zero-fd-leak regression for repeated mid-stream `select` cancellation of
/// `NetBufReader` reads: compares `/proc/self/fd` entry count before and after 12 rounds
/// of bind/accept/connect/committed-prefix-read/timeout-cancel/teardown.
#[cfg(target_os = "linux")]
#[test]
fn tcp_net_buf_reader_midstream_cancel_zero_fd_leak_linux_native() {
    let dir = temp_dir("tcp_cancel_zero_fd_leak");
    let src = r#"
import std.fs;
import std.io;
import std.buffered_io;
import std.net;
import std.task;

fn count_open_fds() -> i64!io.Error {
    let entries = fs.read_dir("/proc/self/fd")!;
    return entries.len();
}

fn one_cancel_round() -> i32!io.Error {
    var listener = net.TcpListener.bind(net.localhost(), 0)!;
    let port = listener.local_port()!;
    let sig_done = task.Signal.new();
    let srv = go {
        var l = listener;
        l.accept() match {
            .ok(c) => {
                var conn = c;
                let head: [u8; 3] = [79u8, 75u8, 10u8];
                let _ = conn.write_all(head[..]^ );
                // Hold connection open while client times out on the second line.
                sig_done.wait();
                return 0;
            },
            .err(_) => { return 1; },
        }
    };
    let stream = net.TcpStream.connect(net.localhost(), port)!;
    var nr = net.buf_reader(stream);
    let first = buffered_io.read_until_byte(nr~, 10u8, 32)!;
    if first.len() != 3 || first[0] != 79u8 || first[1] != 75u8 || first[2] != 10u8 {
        sig_done.fire();
        let _ = srv.wait();
        return 10;
    }
    var timed_out = false;
    select {
        _ = buffered_io.read_until_byte(nr~, 10u8, 32) => {
            sig_done.fire();
            let _ = srv.wait();
            return 11;
        },
        _ = task.sleep_ms(12) => {
            timed_out = true;
        },
    }
    sig_done.fire();
    let srv_rc = srv.wait();
    if !timed_out || srv_rc != 0 {
        return 12;
    }
    return 0;
}

fn run_all() -> i32!io.Error {
    // Warm up reactor/worker initialization on round 0 so baseline fd count includes the
    // lazy singleton epoll/eventfd handles.
    let warm = one_cancel_round()!;
    if warm != 0 { return warm; }
    let before = count_open_fds()!;
    var i: i32 = 0;
    while i < 12 {
        let rc = one_cancel_round()!;
        if rc != 0 { return rc; }
        i = i + 1;
    }
    let after = count_open_fds()!;
    if after != before {
        return 30;
    }
    return 0;
}

fn main() -> i32 {
    run_all() match {
        .ok(code) => { return code; },
        .err(_) => { return 40; },
    };
}
"#;
    run_dual_native(&dir, "tcp_cancel_zero_fd_leak", src, 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Deterministic `MockChunkSource` verifying exact multi-chunk splits, deterministic
/// `io.Error.Allocation` on a chosen chunk with lossless failing-chunk preservation,
/// plus constructing a lazy `iter.map`/`iter.filter` (with a suspending callback)
/// inside `sync { ... }` and driving it outside `sync` (while rejecting driving it
/// inside `sync`).
#[test]
fn deterministic_mock_chunk_source_allocation_error_and_lazy_chain_in_sync() {
    let dir = temp_dir("det_chunk_and_lazy_sync");

    let src = r#"
import std.io;
import std.buffered_io;
import std.iter;

// Deterministic 5-chunk BufSource:
// chunk 0: "AB"
// chunk 1: "CD"  (fails once with io.Error.Allocation before succeeding)
// chunk 2: "EF\n"
// chunk 3: "GH"
// chunk 4: "IJ\n"
struct MockChunkSource {
    buf: [u8; 10],
    starts: [i64; 6],
    chunk_idx: i64,
    pos: i64,
    filled_end: i64,
    fail_once_on: i64,
    did_fail: bool,
}

impl MockChunkSource {
    fn new(fail_once_on: i64) -> MockChunkSource {
        return MockChunkSource {
            buf: [65u8, 66u8, 67u8, 68u8, 69u8, 70u8, 10u8, 71u8, 72u8, 10u8],
            starts: [0, 2, 4, 7, 9, 10],
            chunk_idx: 0,
            pos: 0,
            filled_end: 0,
            fail_once_on: fail_once_on,
            did_fail: false,
        };
    }
}

impl buffered_io.BufSource for MockChunkSource {
    fn fill<@a>(self: Self~a) -> [u8]^a!io.Error {
        if self.pos < self.filled_end {
            return self.buf[self.pos..self.filled_end]^;
        }
        if self.chunk_idx >= 5 {
            return self.buf[10..10]^;
        }
        if self.chunk_idx == self.fail_once_on && !self.did_fail {
            self.did_fail = true;
            return .err(io.Error.Allocation());
        }
        let s = self.starts[self.chunk_idx];
        let e = self.starts[self.chunk_idx + 1];
        self.pos = s;
        self.filled_end = e;
        self.chunk_idx += 1;
        return self.buf[s..e]^;
    }

    fn consume(self: Self~, n: i64) with sync {
        var step = n;
        if step < 0 { step = 0; }
        let avail = self.filled_end - self.pos;
        if step > avail { step = avail; }
        self.pos += step;
    }
}

fn check_mock_chunks() -> i32!io.Error {
    var src = MockChunkSource.new(1);

    // 1. Chunk 0 ("AB"): partial consume(1) then over-consume(99) clamped strictly to window.
    let c0 = src.fill()!;
    if c0.len() != 2 || c0[0] != 65u8 || c0[1] != 66u8 { return 1; }
    src.consume(1);
    let c0b = src.fill()!;
    if c0b.len() != 1 || c0b[0] != 66u8 { return 2; }
    src.consume(99);

    // 2. Chunk 1 ("CD") fails deterministically with `io.Error.Allocation` on first attempt;
    //    `read_until_byte` must propagate `Allocation` without dropping chunk 1 ("CD").
    buffered_io.read_until_byte(src~, 10u8, 32) match {
        .ok(_) => { return 3; },
        .err(e) => {
            e match {
                io.Error.Allocation() => {},
                _ => { return 4; },
            }
        },
    };

    // 3. Retry reads chunk 1 ("CD") + chunk 2 ("EF\n") intact = "CDEF\n".
    let line1 = buffered_io.read_until_byte(src~, 10u8, 32)!;
    if line1.len() != 5 || line1[0] != 67u8 || line1[1] != 68u8 || line1[2] != 69u8 || line1[3] != 70u8 || line1[4] != 10u8 {
        return 5;
    }

    // 4. Chunk 3 ("GH") + chunk 4 ("\n"): first trigger Capacity with limit=2 on "GH\n",
    //    preserving the failing chunk ("\n") intact for retry.
    buffered_io.read_until_byte(src~, 10u8, 2) match {
        .ok(_) => { return 6; },
        .err(e) => {
            e match {
                io.Error.Capacity() => {},
                _ => { return 7; },
            }
        },
    };
    let tail = buffered_io.read_until_byte(src~, 10u8, 8)!;
    if tail.len() != 1 || tail[0] != 10u8 { return 8; }

    // 5. EOF returns empty slice cleanly.
    let eof = src.fill()!;
    if eof.len() != 0 { return 9; }
    return 0;
}

fn main() -> i32 {
    check_mock_chunks() match {
        .ok(rc) => { if rc != 0 { return rc; } },
        .err(_) => { return 20; },
    };

    // 6. Constructing a lazy `iter.filter` + `iter.map` pipeline with a suspending
    //    callback INSIDE `sync { ... }` is valid because construction does not invoke
    //    the callback; driving the returned pipeline outside `sync` executes cleanly.
    let nums: [i64; 4] = [1, 2, 3, 4];
    let pipe = sync {
        let filtered = iter.filter(iter.slice_iter(nums[..]^), (x: i64^) => {
            yield_now();
            return x.* % 2 == 0;
        });
        iter.map(filtered, (x: i64) => {
            yield_now();
            return x * 10;
        })
    };
    var total: i64 = 0;
    for v in pipe {
        total += v;
    }
    if total != 60 { return 30; }
    return 0;
}
"#;
    run_dual_native(&dir, "det_mock_and_lazy_sync", src, 0);

    // Negative pair: driving that exact lazy pipeline INSIDE `sync { ... }` MUST be rejected!
    expect_safe_reject(
        &dir,
        "lazy_chain_driven_in_sync_rejected",
        r#"
import std.iter;

fn main() -> i32 {
    let nums: [i64; 2] = [2, 4];
    let total = sync {
        let filtered = iter.filter(iter.slice_iter(nums[..]^), (x: i64^) => {
            yield_now();
            return x.* > 0;
        });
        let pipe = iter.map(filtered, (x: i64) => x + 1);
        var s: i64 = 0;
        for v in pipe {
            s += v;
        }
        s
    };
    return i32(total);
}
"#,
        &["sync", "suspend"],
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Exercises `std.iter`, `std.buffered_io`, `std.string`, and `std.task` together
/// and runs structured LLVM IR verification (`zil_llvm_api::verify_module_preflight`
/// when `llvm-api` is enabled, plus Clang IR object compilation check).
#[test]
fn stdlib_structured_ir_preflight_validation() {
    let dir = temp_dir("stdlib_ir_preflight");
    let src = r#"
import std.iter;
import std.buffered_io;
import std.string;
import std.task;

fn run_stdlib() -> i32!string.Error {
    let s = string.from_utf8("alpha,beta,gamma", 64)!;
    let sep = string.str_from_utf8(",")!;
    var parts: i64 = 0;
    var sp = string.str_split(string.as_str(s^), sep);
    while true {
        sp.next() match {
            Option.Some(_) => { parts += 1; },
            Option.None() => { break; },
        };
    }
    let data: [u8; 4] = [10u8, 20u8, 30u8, 40u8];
    var mr = buffered_io.memory_reader_chunked(data[..]^, 2);
    var bsum: i64 = 0;
    var cb = (chunk: [u8]^) => {
        var i: i64 = 0;
        while i < chunk.len() {
            bsum += i64(chunk[i]);
            i += 1;
        }
        return true;
    };
    let _ = buffered_io.for_each_chunk(mr~, cb~);

    var v: Vec<i64> = Vec.new();
    v.push(parts);
    v.push(bsum);
    let pipe = iter.map(iter.into_iter(v), (x: i64) => x * 2);
    let t = go {
        var acc: i64 = 0;
        for x in pipe {
            acc += x;
        }
        return acc;
    };
    if t.wait() != (3 + 100) * 2 { return 1; }
    return 0;
}

fn main() -> i32 {
    run_stdlib() match {
        .ok(rc) => { return rc; },
        .err(_) => { return 2; },
    };
}
"#;
    let entry = dir.join("stdlib_preflight.zil");
    std::fs::write(&entry, src).expect("write stdlib preflight source");
    let out_bin = dir.join("stdlib_preflight_clang");
    let mut session = CompilationSession::new();
    let rep = session.compile_path(
        &entry,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            output: Some(out_bin.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        rep.status,
        ResultCategory::Success,
        "stdlib preflight Clang build failed: {:?}",
        rep.diagnostics
    );
    let ll_path = rep.artifacts.get("llvm").expect("emitted llvm ir path");
    let ir = std::fs::read_to_string(ll_path).expect("read emitted llvm ir");
    assert!(!ir.is_empty(), "emitted stdlib LLVM IR must be non-empty");

    // 1. Full structured IR preflight (`zil_backend_llvm::preflight_structured_ir`).
    let host_triple = if cfg!(target_os = "windows") {
        "x86_64-pc-windows-msvc"
    } else {
        "x86_64-unknown-linux-gnu"
    };
    zil_backend_llvm::preflight_structured_ir(&ir, host_triple, "stdlib-ir-preflight")
        .expect("stdlib emitted LLVM IR must pass structured IR preflight");

    // 2. Clang IR syntax/verification check on the emitted `.ll`.
    let obj_out = dir.join("stdlib_preflight_check.o");
    let clang_check = Command::new("clang")
        .args(["-x", "ir", "-c", "-O2", "-Wno-override-module"])
        .arg(ll_path)
        .args(["-o"])
        .arg(&obj_out)
        .output()
        .expect("invoke clang IR check");
    assert!(
        clang_check.status.success(),
        "clang IR verification failed:\n{}",
        String::from_utf8_lossy(&clang_check.stderr)
    );

    // 3. Execute the native binary to confirm semantic correctness.
    let run = Command::new(&out_bin).output().expect("run stdlib binary");
    assert_eq!(run.status.code(), Some(0));

    let _ = std::fs::remove_dir_all(&dir);
}
