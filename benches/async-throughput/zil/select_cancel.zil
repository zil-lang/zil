import std.io;
import std.fs;
import std.task;
import std.time;

fn current_os_threads() -> i64 {
    fs.read_to_bytes("/proc/self/status") match {
        .ok(bytes) => {
            let n = bytes.len();
            var i: i64 = 0i64;
            while i + 8i64 < n {
                if bytes[i] == 84u8 && bytes[i + 1i64] == 104u8 && bytes[i + 2i64] == 114u8 && bytes[i + 3i64] == 101u8 && bytes[i + 4i64] == 97u8 && bytes[i + 5i64] == 100u8 && bytes[i + 6i64] == 115u8 && bytes[i + 7i64] == 58u8 {
                    var j = i + 8i64;
                    while j < n && (bytes[j] == 32u8 || bytes[j] == 9u8) {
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

fn select_racer(sig: task.Signal^, ready: AtomicI64^, fire_ts: AtomicI64^) -> i64 {
    let _ = atomic_fetch_add_ordered(ready, 1i64, MemoryOrder.AcqRel);
    let won = select {
        _ = sig.wait() => 1i64,
        _ = task.sleep_ms(60000u64) => 0i64,
    };
    let now = i64(time.monotonic_ns());
    let base = atomic_load_ordered(fire_ts, MemoryOrder.Acquire);
    if won != 1i64 {
        return -1i64;
    }
    if now >= base {
        return now - base;
    }
    return 0i64;
}

fn cancel_waiter(never: task.Signal^, ready: AtomicI64^, cleaned: AtomicI64^) -> i64 {
    defer {
        let _ = atomic_fetch_add_ordered(cleaned, 1i64, MemoryOrder.AcqRel);
    }
    let _ = atomic_fetch_add_ordered(ready, 1i64, MemoryOrder.AcqRel);
    let won = select {
        _ = never.wait() => 1i64,
        _ = task.sleep_ms(60000u64) => 2i64,
    };
    return won;
}

fn shell_sort(vals: Vec<i64>~) {
    let n = vals.len();
    var gap: i64 = n / 2i64;
    while gap > 0i64 {
        var i: i64 = gap;
        while i < n {
            let temp = vals.at(i).*;
            var j = i;
            while j >= gap {
                let prev = vals.at(j - gap).*;
                if prev <= temp {
                    break;
                }
                vals.at_mut(j).* = prev;
                j -= gap;
            }
            vals.at_mut(j).* = temp;
            i += 1i64;
        }
        gap = gap / 2i64;
    }
}

fn main() -> i32 {
    let n_tasks: i64 = 10000i64;
    let t_start = time.monotonic_ns();
    var max_threads: i64 = 1i64;

    // Phase 1: 10,000-way fan-out select race (Signal vs 60s timer) -> p50 / p99 wake latency
    let sig = task.Signal.new();
    let ready_sel = AtomicI64.new(0i64);
    let fire_ts = AtomicI64.new(0i64);
    var latencies: Vec<i64> = Vec.new();
    let _ = latencies.reserve(n_tasks);
    var sel_ok: i64 = 0i64;

    fanout: {
        var tasks: Vec<Task<@fanout, i64>> = Vec.new();
        let _ = tasks.reserve(n_tasks);
        var i: i64 = 0i64;
        while i < n_tasks {
            tasks.push(go@fanout select_racer(sig^, ready_sel^, fire_ts^));
            i += 1i64;
        }
        while atomic_load_ordered(ready_sel^, MemoryOrder.Acquire) < n_tasks {
            task.sleep_ms(1u64);
        }
        let th = current_os_threads();
        if th > max_threads {
            max_threads = th;
        }
        atomic_store_ordered(fire_ts^, i64(time.monotonic_ns()), MemoryOrder.Release);
        sig.fire();
        loop {
            tasks.pop() match {
                Option.Some(t) => {
                    let lat = t.wait();
                    if lat >= 0i64 {
                        sel_ok += 1i64;
                        latencies.push(lat);
                    }
                }
                Option.None() => { break; }
            };
        }
    }

    shell_sort(latencies~);
    var p50_ns: i64 = 0i64;
    var p99_ns: i64 = 0i64;
    if latencies.len() == n_tasks {
        p50_ns = latencies.at(n_tasks / 2i64).*;
        p99_ns = latencies.at((n_tasks * 99i64) / 100i64).*;
    }

    // Phase 2: 10,000 live waiting select tasks canceled & quiesced at scope exit
    let never = task.Signal.new();
    let ready_can = AtomicI64.new(0i64);
    let cleaned = AtomicI64.new(0i64);
    var quiesce_ns: u64 = 0u64;

    cancel_batch: {
        var ctasks: Vec<Task<@cancel_batch, i64>> = Vec.new();
        let _ = ctasks.reserve(n_tasks);
        var j: i64 = 0i64;
        while j < n_tasks {
            ctasks.push(go@cancel_batch cancel_waiter(never^, ready_can^, cleaned^));
            j += 1i64;
        }
        while atomic_load_ordered(ready_can^, MemoryOrder.Acquire) < n_tasks {
            task.sleep_ms(1u64);
        }
        let th2 = current_os_threads();
        if th2 > max_threads {
            max_threads = th2;
        }
        let t_cancel = time.monotonic_ns();
        loop {
            ctasks.pop() match {
                Option.Some(t) => {
                    let _ = t.cancel();
                }
                Option.None() => { break; }
            };
        }
        quiesce_ns = time.monotonic_ns() - t_cancel;
    }

    let cleaned_final = atomic_load_ordered(cleaned^, MemoryOrder.Acquire);
    let checksum = sel_ok * 100000i64 + cleaned_final;
    let elapsed_ns = time.monotonic_ns() - t_start;
    let _ = io.print("RESULT checksum=");
    let _ = io.print_i64(checksum);
    let _ = io.print(" elapsed_ns=");
    let _ = io.print_i64(i64(elapsed_ns));
    let _ = io.print(" p50_ns=");
    let _ = io.print_i64(p50_ns);
    let _ = io.print(" p99_ns=");
    let _ = io.print_i64(p99_ns);
    let _ = io.print(" quiesce_ns=");
    let _ = io.print_i64(i64(quiesce_ns));
    let _ = io.print(" max_threads=");
    let _ = io.println_i64(max_threads);
    return 0;
}
