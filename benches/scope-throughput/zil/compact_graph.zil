import std.io;
import std.time;

struct Node {
    id: i64,
    weight: i64,
    e0: Node@?,
    e1: Node@?,
    e2: Node@?,
    e3: Node@?,
    bfs_next: Node@?,
    dfs_next: Node@?,
    vis: u8,
}

struct @Graph: u32 {
    root: Node@?,
}

fn push_dfs<@g>(nb_opt: Node@g?, s_top: Node@g?) -> Node@g? {
    nb_opt match {
        Option.Some(nb) => {
            if nb.vis == 1u8 {
                nb.vis = 2u8;
                nb.dfs_next = s_top;
                return Option.Some(nb);
            }
            return s_top;
        }
        Option.None() => { return s_top; }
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

                let nb0 = cur.e0;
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
                let nb1 = cur.e1;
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
                let nb2 = cur.e2;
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
                let nb3 = cur.e3;
                nb3 match {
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

fn run_dfs<@g>(root: Node@g?) -> (i64, i64) {
    var s_top: Node@g? = Option.None;
    var dfs_sum: i64 = 0i64;
    var dfs_count: i64 = 0i64;
    s_top = push_dfs(root, s_top);

    loop {
        let top_opt = s_top;
        top_opt match {
            Option.Some(cur) => {
                s_top = cur.dfs_next;
                dfs_count += 1i64;
                dfs_sum = (dfs_sum + cur.weight * (dfs_count % 29i64 + 1i64)) % 1000000007i64;
                s_top = push_dfs(cur.e3, s_top);
                s_top = push_dfs(cur.e2, s_top);
                s_top = push_dfs(cur.e1, s_top);
                s_top = push_dfs(cur.e0, s_top);
            }
            Option.None() => { break; }
        };
    }
    return (dfs_sum, dfs_count);
}

fn build_graph<@g>(n_nodes: i64) -> Node@g? {
    let first = Node {
        id: 0i64,
        weight: 14i64,
        e0: Option.None,
        e1: Option.None,
        e2: Option.None,
        e3: Option.None,
        bfs_next: Option.None,
        dfs_next: Option.None,
        vis: 0u8,
    }@g;

    var prev = first;
    var f7: Node@g? = Option.Some(first);
    var f31: Node@g? = Option.Some(first);
    var f127: Node@g? = Option.Some(first);
    var i: i64 = 1i64;
    while i < n_nodes {
        let w = ((i * 17i64 + 13i64) % 997i64) + 1i64;
        let cur = Node {
            id: i,
            weight: w,
            e0: Option.None,
            e1: f7,
            e2: f31,
            e3: f127,
            bfs_next: Option.None,
            dfs_next: Option.None,
            vis: 0u8,
        }@g;
        prev.e0 = Option.Some(cur);
        if i >= 7i64 {
            let t7 = f7;
            t7 match {
                Option.Some(n7) => {
                    if i % 3i64 == 0i64 { n7.e1 = Option.Some(cur); }
                    f7 = n7.e0;
                }
                Option.None() => {}
            };
        }
        if i >= 31i64 {
            let t31 = f31;
            t31 match {
                Option.Some(n31) => {
                    if i % 5i64 == 0i64 { n31.e2 = Option.Some(cur); }
                    f31 = n31.e0;
                }
                Option.None() => {}
            };
        }
        if i >= 127i64 {
            let t127 = f127;
            t127 match {
                Option.Some(n127) => {
                    if i % 7i64 == 0i64 { n127.e3 = Option.Some(cur); }
                    f127 = n127.e0;
                }
                Option.None() => {}
            };
        }
        prev = cur;
        i += 1i64;
    }
    prev.e0 = Option.Some(first);
    return Option.Some(first);
}

fn main() -> i32 {
    let n_nodes: i64 = 200000i64;
    let t0 = time.monotonic_ns();

    var g = Graph { root: Option.None };
    g.root = @g { build_graph(n_nodes) };
    let t_built = time.monotonic_ns();

    let (bfs_sum, bfs_count) = run_bfs(g.root);
    let (dfs_sum, dfs_count) = run_dfs(g.root);

    let t_done = time.monotonic_ns();
    let checksum = (bfs_sum * 1000003i64 + dfs_sum + bfs_count + dfs_count) % 1000000007i64;
    let _ = io.print("RESULT checksum=");
    let _ = io.print_i64(checksum);
    let _ = io.print(" elapsed_ns=");
    let _ = io.print_i64(i64(t_done - t0));
    let _ = io.print(" build_ns=");
    let _ = io.print_i64(i64(t_built - t0));
    let _ = io.print(" traverse_ns=");
    let _ = io.println_i64(i64(t_done - t_built));
    return 0;
}
