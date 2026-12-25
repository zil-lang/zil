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

fn producer(ch: task.Chan<i64>^, start: i64, count: i64) -> i64 {
    var i: i64 = 0i64;
    while i < count {
        if !ch.send(start + i) {
            return -1i64;
        }
        i += 1i64;
    }
    return count;
}

fn consumer(ch: task.Chan<i64>^, count: i64) -> i64 {
    var i: i64 = 0i64;
    var sum: i64 = 0i64;
    while i < count {
        ch.recv() match {
            Option.Some(v) => { sum += v; }
            Option.None() => { return -1i64; }
        };
        i += 1i64;
    }
    return sum;
}

fn main() -> i32 {
    let per_worker: i64 = 250000i64;
    let ch = task.Chan.<i64>.new(256i64);
    let t0 = time.monotonic_ns();
    var checksum: i64 = 0i64;
    var max_threads: i64 = 1i64;

    run: {
        let p0 = go@run producer(ch^, 0i64, per_worker);
        let p1 = go@run producer(ch^, per_worker, per_worker);
        let p2 = go@run producer(ch^, per_worker * 2i64, per_worker);
        let p3 = go@run producer(ch^, per_worker * 3i64, per_worker);
        let c0 = go@run consumer(ch^, per_worker);
        let c1 = go@run consumer(ch^, per_worker);
        let c2 = go@run consumer(ch^, per_worker);
        let c3 = go@run consumer(ch^, per_worker);
        let th = current_os_threads();
        if th > max_threads {
            max_threads = th;
        }
        let s0 = p0.wait();
        let s1 = p1.wait();
        let s2 = p2.wait();
        let s3 = p3.wait();
        if s0 + s1 + s2 + s3 != per_worker * 4i64 {
            return 1;
        }
        checksum = c0.wait() + c1.wait() + c2.wait() + c3.wait();
    }

    let elapsed_ns = time.monotonic_ns() - t0;
    let _ = io.print("RESULT checksum=");
    let _ = io.print_i64(checksum);
    let _ = io.print(" elapsed_ns=");
    let _ = io.print_i64(i64(elapsed_ns));
    let _ = io.print(" max_threads=");
    let _ = io.println_i64(max_threads);
    return 0;
}
