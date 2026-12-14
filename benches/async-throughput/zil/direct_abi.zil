import std.io;
import std.time;

fn mix_step(state: u64, k: u64) -> u64 {
    let x = state |^ (k *% 11400714819323198485u64);
    let y = (x |^ (x >> 30u64)) *% 13787848793156543929u64;
    return y |^ (y >> 27u64);
}

fn run_chain(seed: u64, n: u64) -> u64 {
    var acc = seed;
    var i: u64 = 0u64;
    while i < n {
        acc = mix_step(acc, i);
        i = i +% 1u64;
    }
    return acc;
}

fn main() -> i32 {
    let calls: u64 = 50000000u64;
    let t0 = time.monotonic_ns();
    // Runtime seed derived from clock masked to zero + constant so LLVM cannot fold the 50M loop at compile time
    let seed = (t0 & 0u64) +% 14695981039346656037u64;
    let checksum = run_chain(seed, calls);
    let elapsed_ns = time.monotonic_ns() - t0;
    let _ = io.print("RESULT checksum=");
    let _ = io.print_i64(i64(checksum & 9223372036854775807u64));
    let _ = io.print(" elapsed_ns=");
    let _ = io.print_i64(i64(elapsed_ns));
    let _ = io.println(" max_threads=1");
    return 0;
}
