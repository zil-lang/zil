import std.io;
import std.time;

struct Entry {
    id: i64,
    a: i64,
    b: i64,
    c: i64,
}

fn lcg(state: u64) -> u64 {
    return state *% 6364136223846793005u64 +% 1442695040888963407u64;
}

fn main() -> i32 {
    let n_items: i64 = 50000i64;
    let n_churn: i64 = 25000i64;
    let t0 = time.monotonic_ns();

    var pool = Pool.<Entry>.new();
    var keys: Vec<Key<@pool>> = Vec.new();
    let _ = keys.reserve(n_items);

    var i: i64 = 0i64;
    while i < n_items {
        let k = pool.put(Entry {
            id: i,
            a: i * 3i64 + 1i64,
            b: i * 5i64 + 7i64,
            c: i % 97i64,
        });
        keys.push(k);
        i += 1i64;
    }
    let t_built = time.monotonic_ns();

    // Bulk pseudo-random delete + stale-key verification + re-insert
    var rng: u64 = 2463534242u64;
    var removed_sum: i64 = 0i64;
    var stale_none: i64 = 0i64;
    i = 0i64;
    while i < n_churn {
        rng = lcg(rng);
        let idx = i64((rng >> 16u64) % u64(n_items));
        let old_k = keys.at(idx).*;
        pool.remove(old_k) match {
            Option.Some(e) => {
                removed_sum = (removed_sum + e.a + e.b + e.c) % 1000000007i64;
                // Stale key must return None
                pool.get(old_k) match {
                    Option.Some(_) => { return 1; }
                    Option.None() => { stale_none += 1i64; }
                };
                let new_k = pool.put(Entry {
                    id: idx,
                    a: i * 7i64 + 3i64,
                    b: idx * 11i64 + 2i64,
                    c: (i + idx) % 89i64,
                });
                keys.at_mut(idx).* = new_k;
            }
            Option.None() => { return 2; }
        };
        i += 1i64;
    }

    // Final full scan lookup across all 200,000 live keys
    var live_sum: i64 = 0i64;
    i = 0i64;
    while i < n_items {
        let k = keys.at(i).*;
        pool.get(k) match {
            Option.Some(e) => {
                live_sum = (live_sum + e.a + e.b + e.c) % 1000000007i64;
            }
            Option.None() => { return 3; }
        };
        i += 1i64;
    }

    let t_done = time.monotonic_ns();
    let checksum = (removed_sum * 1009i64 + live_sum + stale_none + i64(pool.len())) % 1000000007i64;
    let _ = io.print("RESULT checksum=");
    let _ = io.print_i64(checksum);
    let _ = io.print(" elapsed_ns=");
    let _ = io.print_i64(i64(t_done - t0));
    let _ = io.print(" build_ns=");
    let _ = io.print_i64(i64(t_built - t0));
    let _ = io.print(" churn_ns=");
    let _ = io.println_i64(i64(t_done - t_built));
    return 0;
}
