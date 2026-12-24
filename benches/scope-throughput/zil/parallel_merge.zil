import std.io;
import std.task;
import std.time;

struct Node {
    id: i64,
    weight: i64,
    next: Node@?,
    skip: Node@?,
    cross: Node@?,
    bfs_next: Node@?,
    vis: u8,
}

struct ShardEnds {
    first: Node@?,
    mid: Node@?,
    last: Node@?,
}

struct @Graph: u32 {
    root: Node@?,
}

struct ShardSpec {
    id: i64,
    weight: i64,
    skip_back: i64,
}

fn mix64(x_in: u64) -> u64 {
    var x = x_in;
    x = (x |^ (x >> 30u64)) *% 13787848793156543929u64;
    x = (x |^ (x >> 27u64)) *% 10723151780598845931u64;
    return x |^ (x >> 31u64);
}

fn build_shard_specs(shard_id: i64, per_shard: i64) -> Vec<ShardSpec> {
    var specs: Vec<ShardSpec> = Vec.new();
    let _ = specs.reserve(per_shard);
    let base = shard_id * per_shard;
    var i: i64 = 0i64;
    while i < per_shard {
        var h = u64(base + i) *% 11400714819323198485u64 +% 14695981039346656037u64;
        var r: i64 = 0i64;
        while r < 4i64 {
            h = mix64(h);
            r += 1i64;
        }
        let weight = i64(h % 997u64) + 1i64;
        let skip_back = i64((h >> 16u64) % 3u64);
        specs.push(ShardSpec { id: base + i, weight: weight, skip_back: skip_back });
        i += 1i64;
    }
    return specs;
}

fn commit_shard_into<@s>(specs: Vec<ShardSpec>, per_shard: i64) -> ShardEnds@s? {
    let sp0 = specs.at(0i64).*;
    let first = Node { id: sp0.id, weight: sp0.weight, next: Option.None, skip: Option.None, cross: Option.None, bfs_next: Option.None, vis: 0u8 }@s;
    var prev = first;
    var mid = first;
    var f5: Node@s? = Option.Some(first);
    var f17: Node@s? = Option.Some(first);
    var f61: Node@s? = Option.Some(first);
    var i: i64 = 1i64;
    while i < per_shard {
        let sp = specs.at(i).*;
        var target: Node@s? = f5;
        if sp.skip_back == 1i64 { target = f17; }
        if sp.skip_back == 2i64 { target = f61; }
        let cur = Node { id: sp.id, weight: sp.weight, next: Option.None, skip: target, cross: Option.None, bfs_next: Option.None, vis: 0u8 }@s;
        prev.next = Option.Some(cur);
        if i == per_shard / 2i64 { mid = cur; }
        if i >= 5i64 {
            let t5 = f5;
            t5 match {
                Option.Some(n) => { f5 = n.next; }
                Option.None() => {}
            };
        }
        if i >= 17i64 {
            let t17 = f17;
            t17 match {
                Option.Some(n) => { f17 = n.next; }
                Option.None() => {}
            };
        }
        if i >= 61i64 {
            let t61 = f61;
            t61 match {
                Option.Some(n) => { f61 = n.next; }
                Option.None() => {}
            };
        }
        prev = cur;
        i += 1i64;
    }
    return Option.Some(ShardEnds { first: Option.Some(first), mid: Option.Some(mid), last: Option.Some(prev) }@s);
}

fn link_next<@g>(from_opt: Node@g?, to_opt: Node@g?) {
    from_opt match {
        Option.Some(f) => { f.next = to_opt; }
        Option.None() => {}
    };
}

fn link_cross<@g>(from_opt: Node@g?, to_opt: Node@g?) {
    from_opt match {
        Option.Some(f) => { f.cross = to_opt; }
        Option.None() => {}
    };
}

fn link_shards<@g>(h0: ShardEnds@g?, h1: ShardEnds@g?, h2: ShardEnds@g?, h3: ShardEnds@g?) -> Node@g? {
    h0 match {
        Option.Some(s0) => {
            h1 match {
                Option.Some(s1) => {
                    h2 match {
                        Option.Some(s2) => {
                            h3 match {
                                Option.Some(s3) => {
                                    link_next(s0.last, s1.first);
                                    link_next(s1.last, s2.first);
                                    link_next(s2.last, s3.first);
                                    link_next(s3.last, s0.first);
                                    link_cross(s0.mid, s2.mid);
                                    link_cross(s1.mid, s3.mid);
                                    link_cross(s2.mid, s0.mid);
                                    link_cross(s3.mid, s1.mid);
                                    return s0.first;
                                }
                                Option.None() => { return Option.None; }
                            };
                        }
                        Option.None() => { return Option.None; }
                    };
                }
                Option.None() => { return Option.None; }
            };
        }
        Option.None() => { return Option.None; }
    };
}

fn run_bfs<@g>(root: Node@g?) -> (i64, i64) {
    var q_head: Node@g? = Option.None;
    var q_tail: Node@g? = Option.None;
    root match {
        Option.Some(r) => {
            r.vis = 1u8;
            r.bfs_next = Option.None;
            q_head = Option.Some(r);
            q_tail = Option.Some(r);
        }
        Option.None() => {}
    };

    var bfs_sum: i64 = 0i64;
    var bfs_count: i64 = 0i64;
    loop {
        let cur_opt = q_head;
        cur_opt match {
            Option.Some(cur) => {
                q_head = cur.bfs_next;
                let nxt_opt = q_head;
                nxt_opt match {
                    Option.Some(_) => {}
                    Option.None() => { q_tail = Option.None; }
                };
                bfs_count += 1i64;
                bfs_sum = (bfs_sum + cur.weight * (bfs_count % 31i64 + 1i64)) % 1000000007i64;

                let nb0 = cur.next;
                nb0 match {
                    Option.Some(nb) => {
                        if nb.vis == 0u8 {
                            nb.vis = 1u8;
                            nb.bfs_next = Option.None;
                            let to = q_tail;
                            to match {
                                Option.Some(t) => { t.bfs_next = Option.Some(nb); q_tail = Option.Some(nb); }
                                Option.None() => { q_head = Option.Some(nb); q_tail = Option.Some(nb); }
                            };
                        }
                    }
                    Option.None() => {}
                };
                let nb1 = cur.skip;
                nb1 match {
                    Option.Some(nb) => {
                        if nb.vis == 0u8 {
                            nb.vis = 1u8;
                            nb.bfs_next = Option.None;
                            let to = q_tail;
                            to match {
                                Option.Some(t) => { t.bfs_next = Option.Some(nb); q_tail = Option.Some(nb); }
                                Option.None() => { q_head = Option.Some(nb); q_tail = Option.Some(nb); }
                            };
                        }
                    }
                    Option.None() => {}
                };
                let nb2 = cur.cross;
                nb2 match {
                    Option.Some(nb) => {
                        if nb.vis == 0u8 {
                            nb.vis = 1u8;
                            nb.bfs_next = Option.None;
                            let to = q_tail;
                            to match {
                                Option.Some(t) => { t.bfs_next = Option.Some(nb); q_tail = Option.Some(nb); }
                                Option.None() => { q_head = Option.Some(nb); q_tail = Option.Some(nb); }
                            };
                        }
                    }
                    Option.None() => {}
                };
            }
            Option.None() => { break; }
        };
    }
    return (bfs_sum, bfs_count);
}

fn main() -> i32 {
    let per_shard: i64 = 50000i64;
    let t0 = time.monotonic_ns();

    // Step 1: Parallel shard synthesis across 4 `go` tasks
    var spec0: Vec<ShardSpec> = Vec.new();
    var spec1: Vec<ShardSpec> = Vec.new();
    var spec2: Vec<ShardSpec> = Vec.new();
    var spec3: Vec<ShardSpec> = Vec.new();
    workers: {
        let t_s0 = go@workers build_shard_specs(0i64, per_shard);
        let t_s1 = go@workers build_shard_specs(1i64, per_shard);
        let t_s2 = go@workers build_shard_specs(2i64, per_shard);
        let t_s3 = go@workers build_shard_specs(3i64, per_shard);
        spec0 = t_s0.wait();
        spec1 = t_s1.wait();
        spec2 = t_s2.wait();
        spec3 = t_s3.wait();
    }
    let t_parallel = time.monotonic_ns();

    // Step 2: Merge-block commit (`@g { ... }`) for all 4 shards into compact scope `@Graph: u32`
    var g = Graph { root: Option.None };
    let h0 = @g { commit_shard_into(spec0, per_shard) };
    let h1 = @g { commit_shard_into(spec1, per_shard) };
    let h2 = @g { commit_shard_into(spec2, per_shard) };
    let h3 = @g { commit_shard_into(spec3, per_shard) };

    // Step 3: Cross-link committed shards across boundaries
    g.root = link_shards(h0, h1, h2, h3);
    let t_merged = time.monotonic_ns();

    // Step 4: Intrusive BFS traversal across all 200,000 merged nodes
    let (bfs_sum, bfs_count) = run_bfs(g.root);

    let t_done = time.monotonic_ns();
    let checksum = (bfs_sum * 1009i64 + bfs_count) % 1000000007i64;
    let _ = io.print("RESULT checksum=");
    let _ = io.print_i64(checksum);
    let _ = io.print(" elapsed_ns=");
    let _ = io.print_i64(i64(t_done - t0));
    let _ = io.print(" parallel_ns=");
    let _ = io.print_i64(i64(t_parallel - t0));
    let _ = io.print(" merge_ns=");
    let _ = io.println_i64(i64(t_merged - t_parallel));
    return 0;
}
