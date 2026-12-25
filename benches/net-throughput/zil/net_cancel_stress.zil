// Concurrent connection timeout & cancellation quiescence stress benchmark (ZIL 0.9).
// Runs 1,000 connections (4 waves x 250 concurrent connections):
//   - Even connections: server replies "OK" immediately; client reads inside select+timeout.
//   - Odd connections: server stays silent; client cancels via select+sleep_ms(60) and closes,
//     triggering immediate reactor disarm + server EOF teardown.
// Verifies exact counts (500 ok + 500 cancelled), deterministic checksum, and zero fd leak.
import std.io;
import std.net;
import std.task;
import std.time;

extern "C" fn pipe(fds: i32~&) -> i32;
extern "C" fn close(fd: i32) -> i32;

fn probe_lowest_fd() -> i32 {
    var fds: [i32; 2] = [-1, -1];
    var rc: i32 = -1;
    trust { rc = pipe(fds[0].~&); }
    if rc != 0 { return -1; }
    let low = fds[0];
    trust {
        close(fds[0]);
        close(fds[1]);
    }
    return low;
}

fn server_conn_handler(conn: net.TcpStream, closed_cnt: AtomicI64^) {
    var stream = conn;
    var req: [u8; 4] = [0u8, 0u8, 0u8, 0u8];
    stream.read(req[0..4]~) match {
        .ok(n) => {
            if n > 0i64 && req[0] == 49u8 {
                let _ = stream.write_all("OK");
            } else if n > 0i64 {
                // Silent/stalled path: wait until peer cancels & closes (EOF).
                var drain: [u8; 4] = [0u8, 0u8, 0u8, 0u8];
                let _ = stream.read(drain[0..4]~);
            }
        },
        .err(_) => {}
    };
    let _ = stream.close();
    let _ = atomic_fetch_add_ordered(closed_cnt, 1i64, MemoryOrder.AcqRel);
}

fn server_accept_loop(listener: net.TcpListener^, stop_sig: task.Signal^, closed_cnt: AtomicI64^) {
    conns: {
        var running = true;
        while running {
            select {
                res = listener.accept() => {
                    res match {
                        .err(_) => { running = false; },
                        .ok(stream) => {
                            let _ = go@conns server_conn_handler(stream, closed_cnt);
                        }
                    };
                }
                _ = stop_sig.wait() => {
                    running = false;
                }
            }
        }
    }
}

fn client_one(port: i32, id: i32, ok_cnt: AtomicI64^, canc_cnt: AtomicI64^) -> i64 {
    let fast = (id % 2) == 0;
    net.TcpStream.connect(net.localhost(), port) match {
        .err(_) => { return -1i64; },
        .ok(conn) => {
            var stream = conn;
            let tag = if fast { "1" } else { "0" };
            stream.write_all(tag) match {
                .err(_) => { let _ = stream.close(); return -2i64; },
                .ok(_) => {}
            };
            var rbuf: [u8; 4] = [0u8, 0u8, 0u8, 0u8];
            var got_ok = false;
            var timed_out = false;
            select {
                r = stream.read(rbuf[0..4]~) => {
                    r match {
                        .ok(n) => {
                            if n == 2i64 && rbuf[0] == 79u8 && rbuf[1] == 75u8 {
                                got_ok = true;
                            }
                        },
                        .err(_) => {}
                    };
                }
                _ = task.sleep_ms(60u64) => {
                    timed_out = true;
                }
            }
            let _ = stream.close();
            if fast && got_ok {
                let _ = atomic_fetch_add_ordered(ok_cnt, 1i64, MemoryOrder.AcqRel);
                return i64(id) + 1i64;
            }
            if !fast && timed_out {
                let _ = atomic_fetch_add_ordered(canc_cnt, 1i64, MemoryOrder.AcqRel);
                return i64(id) * 3i64 + 7i64;
            }
            return -3i64;
        }
    };
}

fn run_wave(port: i32, base: i32, count: i32, ok_cnt: AtomicI64^, canc_cnt: AtomicI64^) -> i64 {
    var checksum: i64 = 0i64;
    var failed = false;
    wave: {
        var tasks: Vec<Task<@wave, i64>> = Vec.new();
        var i: i32 = 0;
        while i < count {
            tasks.push(go@wave client_one(port, base + i, ok_cnt, canc_cnt));
            i += 1;
        }
        loop {
            tasks.pop() match {
                Option.Some(t) => {
                    let v = t.wait();
                    if v < 0i64 { failed = true; } else { checksum += v; }
                },
                Option.None() => { break; }
            };
        }
    }
    if failed { return -1i64; }
    return checksum;
}

fn run_bench_with_listener(listener: net.TcpListener^, port: i32) -> i32 {
    let stop_sig = task.Signal.new();
    let closed_cnt = AtomicI64.new(0i64);
    let ok_cnt = AtomicI64.new(0i64);
    let canc_cnt = AtomicI64.new(0i64);
    var total_ns: i64 = 0i64;
    var quiesce_ns: i64 = 0i64;
    var checksum: i64 = 0i64;
    var fd_before: i32 = -1;
    var fd_after: i32 = -1;

    srv: {
        let st = go@srv server_accept_loop(listener, stop_sig^, closed_cnt^);
        // Warmup 2 connections so lazy epoll + worker pool are initialized before fd probe.
        let w = run_wave(port, 0, 2, ok_cnt^, canc_cnt^);
        if w < 0i64 { stop_sig.fire(); let _ = st.wait(); return 10; }
        // Wait briefly for warmup server handlers to close before baseline probe.
        while atomic_load_ordered(closed_cnt^, MemoryOrder.Acquire) < 2i64 {
            task.sleep_ms(1u64);
        }
        fd_before = probe_lowest_fd();
        atomic_store_ordered(ok_cnt^, 0i64, MemoryOrder.Release);
        atomic_store_ordered(canc_cnt^, 0i64, MemoryOrder.Release);
        atomic_store_ordered(closed_cnt^, 0i64, MemoryOrder.Release);

        let t0 = time.monotonic_ns();
        let c1 = run_wave(port, 0, 250, ok_cnt^, canc_cnt^);
        let c2 = run_wave(port, 250, 250, ok_cnt^, canc_cnt^);
        let c3 = run_wave(port, 500, 250, ok_cnt^, canc_cnt^);
        let c4 = run_wave(port, 750, 250, ok_cnt^, canc_cnt^);
        let t_q0 = time.monotonic_ns();
        stop_sig.fire();
        let _ = st.wait();
        let t1 = time.monotonic_ns();
        total_ns = i64(t1 - t0);
        quiesce_ns = i64(t1 - t_q0);
        if c1 < 0i64 || c2 < 0i64 || c3 < 0i64 || c4 < 0i64 { return 11; }
        checksum = c1 + c2 + c3 + c4;
    }
    fd_after = probe_lowest_fd();

    let ok_n = atomic_load_ordered(ok_cnt^, MemoryOrder.Acquire);
    let canc_n = atomic_load_ordered(canc_cnt^, MemoryOrder.Acquire);
    let closed_n = atomic_load_ordered(closed_cnt^, MemoryOrder.Acquire);
    if ok_n != 500i64 || canc_n != 500i64 || closed_n != 1000i64 { return 12; }
    if fd_before < 0 || fd_after != fd_before { return 13; }

    let _ = io.print("OK ok=");
    let _ = io.print_i64(ok_n);
    let _ = io.print(" cancelled=");
    let _ = io.print_i64(canc_n);
    let _ = io.print(" checksum=");
    let _ = io.print_i64(checksum);
    let _ = io.print(" total_ns=");
    let _ = io.print_i64(total_ns);
    let _ = io.print(" quiesce_ns=");
    let _ = io.print_i64(quiesce_ns);
    let _ = io.print(" fd_delta=");
    let _ = io.println_i64(i64(fd_after - fd_before));
    return 0;
}

fn main() -> i32 {
    net.TcpListener.bind(net.localhost(), 0) match {
        .err(_) => { return 1; },
        .ok(bound) => {
            var listener = bound;
            var port: i32 = 0;
            listener.local_port() match {
                .err(_) => { return 2; },
                .ok(p) => { port = p; }
            };
            let rc = run_bench_with_listener(listener^, port);
            let _ = listener.close();
            return rc;
        }
    };
}
