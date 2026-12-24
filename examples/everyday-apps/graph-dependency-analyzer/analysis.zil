// Topological build order, build depth levels, cycle extraction, transitive closure, and BFS shortest path.
import graph;

pub struct TopoReport {
    pub is_cyclic: bool,
    order: Vec<i64>,
    levels: Vec<i64>,
    cycle: Vec<i64>,
}

pub fn report_order_len(rep: TopoReport^) -> i64 {
    return rep.order.len();
}

pub fn report_order_at(rep: TopoReport^, idx: i64) -> i64 {
    return rep.order.at(idx).*;
}

pub fn report_level_at(rep: TopoReport^, node_id: i64) -> i64 {
    return rep.levels.at(node_id).*;
}

pub fn report_cycle_len(rep: TopoReport^) -> i64 {
    return rep.cycle.len();
}

pub fn report_cycle_at(rep: TopoReport^, idx: i64) -> i64 {
    return rep.cycle.at(idx).*;
}

fn push_i64(items: Vec<i64>~, val: i64) -> ()!graph.GraphError {
    let cur = items.len();
    if cur >= items.capacity() {
        var next: i64 = 8;
        if cur >= 8 { next = cur * 2; }
        if !items.reserve(next) { return .err(graph.GraphError.Allocation); }
    }
    items.try_push(val) match {
        .ok(()) => { return (); },
        .err(_) => { return .err(graph.GraphError.Allocation); }
    };
}

fn fill_i64(n: i64, init_val: i64) -> Vec<i64>!graph.GraphError {
    var out: Vec<i64> = Vec.new();
    if !out.reserve(n) { return .err(graph.GraphError.Allocation); }
    var i: i64 = 0;
    while i < n {
        out.try_push(init_val) match {
            .err(_) => { return .err(graph.GraphError.Allocation); },
            .ok(()) => {}
        };
        i += 1;
    }
    return out;
}

fn sort_ids_by_name(g: graph.DepGraph^, ids: Vec<i64>~) {
    let n = ids.len();
    var a: i64 = 1;
    while a < n {
        let key_id = ids.at(a).*;
        var b = a - 1;
        while b >= 0 {
            let cur_id = ids.at(b).*;
            if graph.bytes_cmp(graph.node_name(g, cur_id), graph.node_name(g, key_id)) > 0 {
                let dst = ids.at_mut(b + 1);
                dst.* = cur_id;
                b -= 1;
            } else {
                break;
            }
        }
        let place = ids.at_mut(b + 1);
        place.* = key_id;
        a += 1;
    }
}

fn extract_cycle_from_dfs(g: graph.DepGraph^) -> Vec<i64>!graph.GraphError {
    let n = graph.node_count(g);
    let m = graph.edge_count(g);
    // state: 0 = unvisited, 1 = on active stack, 2 = completed
    var state = fill_i64(n, 0)!;
    var parent = fill_i64(n, -1)!;
    var next_edge = fill_i64(n, 0)!;
    var stack: Vec<i64> = Vec.new();
    var cycle: Vec<i64> = Vec.new();

    // Try starting nodes in lexicographic name order for deterministic cycle reporting.
    var seeds: Vec<i64> = Vec.new();
    var s: i64 = 0;
    while s < n {
        push_i64(seeds~, s)!;
        s += 1;
    }
    sort_ids_by_name(g, seeds~);

    var seed_pos: i64 = 0;
    while seed_pos < n {
        let start = seeds.at(seed_pos).*;
        if state.at(start).* == 0 {
            let st_slot = state.at_mut(start);
            st_slot.* = 1;
            push_i64(stack~, start)!;
            while stack.len() > 0 {
                let u = stack.at(stack.len() - 1).*;
                var e_idx = next_edge.at(u).*;
                var advanced = false;
                while e_idx < m {
                    let edge = graph.edge_at(g, e_idx);
                    e_idx += 1;
                    if edge.dependent == u {
                        let ne_slot = next_edge.at_mut(u);
                        ne_slot.* = e_idx;
                        let v = edge.prerequisite;
                        let v_state = state.at(v).*;
                        if v_state == 1 {
                            // Back-edge u -> v closes a directed cycle!
                            // Reconstruct forward path: v -> ... -> u -> v.
                            var rev: Vec<i64> = Vec.new();
                            push_i64(rev~, v)!;
                            var cur = u;
                            while cur != v && cur >= 0 {
                                push_i64(rev~, cur)!;
                                cur = parent.at(cur).*;
                            }
                            push_i64(rev~, v)!;
                            while rev.len() > 0 {
                                rev.pop() match {
                                    Option.None() => { return .err(graph.GraphError.Allocation); },
                                    Option.Some(node_id) => {
                                        push_i64(cycle~, node_id)!
                                    }
                                };
                            }
                            return cycle;
                        } else if v_state == 0 {
                            let p_slot = parent.at_mut(v);
                            p_slot.* = u;
                            let vs_slot = state.at_mut(v);
                            vs_slot.* = 1;
                            push_i64(stack~, v)!;
                            advanced = true;
                            break;
                        }
                    }
                }
                if !advanced {
                    let ne_done = next_edge.at_mut(u);
                    ne_done.* = m;
                    let done_slot = state.at_mut(u);
                    done_slot.* = 2;
                    stack.pop() match {
                        Option.Some(_) => {},
                        Option.None() => { return .err(graph.GraphError.Allocation); }
                    };
                }
            }
        }
        seed_pos += 1;
    }
    return cycle;
}

// Kahn's topological sort with deterministic lexicographic tie-breaking and depth levels.
pub fn analyze(g: graph.DepGraph^) -> TopoReport!graph.GraphError {
    let n = graph.node_count(g);
    let m = graph.edge_count(g);
    var in_degree = fill_i64(n, 0)!;
    var emitted = fill_i64(n, 0)!;
    var levels = fill_i64(n, 0)!;

    var e: i64 = 0;
    while e < m {
        let edge = graph.edge_at(g, e);
        let deg_slot = in_degree.at_mut(edge.dependent);
        deg_slot.* = deg_slot.* + 1;
        e += 1;
    }

    var order: Vec<i64> = Vec.new();
    loop {
        var best: i64 = -1;
        var i: i64 = 0;
        while i < n {
            if emitted.at(i).* == 0 && in_degree.at(i).* == 0 {
                if best < 0 {
                    best = i;
                } else if graph.bytes_cmp(graph.node_name(g, i), graph.node_name(g, best)) < 0 {
                    best = i;
                }
            }
            i += 1;
        }
        if best < 0 { break; }

        let em_slot = emitted.at_mut(best);
        em_slot.* = 1;
        push_i64(order~, best)!;

        let best_level = levels.at(best).*;
        var ei: i64 = 0;
        while ei < m {
            let edge = graph.edge_at(g, ei);
            if edge.prerequisite == best {
                let d_slot = in_degree.at_mut(edge.dependent);
                d_slot.* = d_slot.* - 1;
                let lvl_slot = levels.at_mut(edge.dependent);
                if best_level + 1 > lvl_slot.* {
                    lvl_slot.* = best_level + 1;
                }
            }
            ei += 1;
        }
    }

    if order.len() < n {
        let cycle = extract_cycle_from_dfs(g)!;
        return TopoReport {
            is_cyclic: true,
            order: order,
            levels: levels,
            cycle: cycle
        };
    }

    let empty_cycle: Vec<i64> = Vec.new();
    return TopoReport {
        is_cyclic: false,
        order: order,
        levels: levels,
        cycle: empty_cycle
    };
}

// Computes all transitive dependencies reachable from `start` via generic `graph.Queue<i64>`.
pub fn transitive_deps(g: graph.DepGraph^, start: i64) -> Vec<i64>!graph.GraphError {
    let n = graph.node_count(g);
    let m = graph.edge_count(g);
    if start < 0 || start >= n { return .err(graph.GraphError.InvalidNode); }

    var visited = fill_i64(n, 0)!;
    let v_start = visited.at_mut(start);
    v_start.* = 1;

    var q = graph.queue_new::<i64>();
    graph.queue_push::<i64>(q~, start) match {
        .err(_) => { return .err(graph.GraphError.Allocation); },
        .ok(_) => {}
    };

    var deps: Vec<i64> = Vec.new();
    while !graph.queue_is_empty::<i64>(q^) {
        graph.queue_pop::<i64>(q~) match {
            Option.None() => { break; },
            Option.Some(u) => {
                var ei: i64 = 0;
                while ei < m {
                    let edge = graph.edge_at(g, ei);
                    if edge.dependent == u {
                        let v = edge.prerequisite;
                        if visited.at(v).* == 0 {
                            let v_slot = visited.at_mut(v);
                            v_slot.* = 1;
                            push_i64(deps~, v)!;
                            graph.queue_push::<i64>(q~, v) match {
                                .err(_) => { return .err(graph.GraphError.Allocation); },
                                .ok(_) => {}
                            };
                        }
                    }
                    ei += 1;
                }
            }
        };
    }

    sort_ids_by_name(g, deps~);
    return deps;
}

// Computes the shortest dependency path `from -> ... -> to` using BFS on `graph.Queue<i64>`.
pub fn shortest_path(g: graph.DepGraph^, from: i64, to: i64) -> Vec<i64>!graph.GraphError {
    let n = graph.node_count(g);
    let m = graph.edge_count(g);
    if from < 0 || from >= n || to < 0 || to >= n {
        return .err(graph.GraphError.InvalidNode);
    }

    var path: Vec<i64> = Vec.new();
    if from == to {
        push_i64(path~, from)!;
        return path;
    }

    var visited = fill_i64(n, 0)!;
    var prev = fill_i64(n, -1)!;
    let v_from = visited.at_mut(from);
    v_from.* = 1;

    var q = graph.queue_new::<i64>();
    graph.queue_push::<i64>(q~, from) match {
        .err(_) => { return .err(graph.GraphError.Allocation); },
        .ok(_) => {}
    };

    var found = false;
    while !graph.queue_is_empty::<i64>(q^) && !found {
        graph.queue_pop::<i64>(q~) match {
            Option.None() => { break; },
            Option.Some(u) => {
                // Collect outgoing neighbors in lexicographic name order for deterministic BFS paths.
                var neighbors: Vec<i64> = Vec.new();
                var ei: i64 = 0;
                while ei < m {
                    let edge = graph.edge_at(g, ei);
                    if edge.dependent == u {
                        push_i64(neighbors~, edge.prerequisite)!;
                    }
                    ei += 1;
                }
                sort_ids_by_name(g, neighbors~);
                var ni: i64 = 0;
                while ni < neighbors.len() {
                    let v = neighbors.at(ni).*;
                    if visited.at(v).* == 0 {
                        let vs = visited.at_mut(v);
                        vs.* = 1;
                        let ps = prev.at_mut(v);
                        ps.* = u;
                        if v == to {
                            found = true;
                            break;
                        }
                        graph.queue_push::<i64>(q~, v) match {
                            .err(_) => { return .err(graph.GraphError.Allocation); },
                            .ok(_) => {}
                        };
                    }
                    ni += 1;
                }
            }
        };
    }

    if !found {
        return path;
    }

    var rev: Vec<i64> = Vec.new();
    var cur = to;
    while cur >= 0 {
        push_i64(rev~, cur)!;
        cur = prev.at(cur).*;
    }
    while rev.len() > 0 {
        rev.pop() match {
            Option.None() => { return .err(graph.GraphError.Allocation); },
            Option.Some(node_id) => {
                push_i64(path~, node_id)!
            }
        };
    }
    return path;
}
