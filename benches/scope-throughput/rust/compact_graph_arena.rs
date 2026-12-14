use std::time::Instant;

const NONE_IDX: u32 = u32::MAX;

struct Node {
    #[allow(dead_code)]
    id: i64,
    weight: i64,
    e0: u32,
    e1: u32,
    e2: u32,
    e3: u32,
    bfs_next: u32,
    dfs_next: u32,
    vis: u8,
}

#[inline]
fn enqueue_bfs(nodes: &mut [Node], nb: u32, q_head: &mut u32, q_tail: &mut u32) {
    if nb != NONE_IDX && nodes[nb as usize].vis == 0 {
        nodes[nb as usize].vis = 1;
        nodes[nb as usize].bfs_next = NONE_IDX;
        if *q_tail != NONE_IDX {
            nodes[*q_tail as usize].bfs_next = nb;
            *q_tail = nb;
        } else {
            *q_head = nb;
            *q_tail = nb;
        }
    }
}

#[inline]
fn push_dfs(nodes: &mut [Node], nb: u32, s_top: &mut u32) {
    if nb != NONE_IDX && nodes[nb as usize].vis == 1 {
        nodes[nb as usize].vis = 2;
        nodes[nb as usize].dfs_next = *s_top;
        *s_top = nb;
    }
}

fn main() {
    let n_nodes: usize = 200_000;
    let t0 = Instant::now();

    let mut nodes: Vec<Node> = Vec::with_capacity(n_nodes);
    nodes.push(Node {
        id: 0,
        weight: 14,
        e0: NONE_IDX,
        e1: NONE_IDX,
        e2: NONE_IDX,
        e3: NONE_IDX,
        bfs_next: NONE_IDX,
        dfs_next: NONE_IDX,
        vis: 0,
    });

    let mut prev: u32 = 0;
    let mut f7: u32 = 0;
    let mut f31: u32 = 0;
    let mut f127: u32 = 0;
    for i in 1..n_nodes {
        let ii = i as i64;
        let w = ((ii * 17 + 13) % 997) + 1;
        let cur = i as u32;
        nodes.push(Node {
            id: ii,
            weight: w,
            e0: NONE_IDX,
            e1: f7,
            e2: f31,
            e3: f127,
            bfs_next: NONE_IDX,
            dfs_next: NONE_IDX,
            vis: 0,
        });
        nodes[prev as usize].e0 = cur;
        if i >= 7 {
            if i % 3 == 0 {
                nodes[f7 as usize].e1 = cur;
            }
            f7 = nodes[f7 as usize].e0;
        }
        if i >= 31 {
            if i % 5 == 0 {
                nodes[f31 as usize].e2 = cur;
            }
            f31 = nodes[f31 as usize].e0;
        }
        if i >= 127 {
            if i % 7 == 0 {
                nodes[f127 as usize].e3 = cur;
            }
            f127 = nodes[f127 as usize].e0;
        }
        prev = cur;
    }
    nodes[prev as usize].e0 = 0;
    let t_built = Instant::now();

    // Intrusive BFS
    let mut q_head: u32 = NONE_IDX;
    let mut q_tail: u32 = NONE_IDX;
    let mut bfs_sum: i64 = 0;
    let mut bfs_count: i64 = 0;
    enqueue_bfs(&mut nodes, 0, &mut q_head, &mut q_tail);

    while q_head != NONE_IDX {
        let cur = q_head;
        let next = nodes[cur as usize].bfs_next;
        q_head = next;
        if q_head == NONE_IDX {
            q_tail = NONE_IDX;
        }
        let w = nodes[cur as usize].weight;
        let e0 = nodes[cur as usize].e0;
        let e1 = nodes[cur as usize].e1;
        let e2 = nodes[cur as usize].e2;
        let e3 = nodes[cur as usize].e3;
        bfs_count += 1;
        bfs_sum = (bfs_sum + w * (bfs_count % 31 + 1)) % 1_000_000_007;
        enqueue_bfs(&mut nodes, e0, &mut q_head, &mut q_tail);
        enqueue_bfs(&mut nodes, e1, &mut q_head, &mut q_tail);
        enqueue_bfs(&mut nodes, e2, &mut q_head, &mut q_tail);
        enqueue_bfs(&mut nodes, e3, &mut q_head, &mut q_tail);
    }

    // Intrusive DFS
    let mut s_top: u32 = NONE_IDX;
    let mut dfs_sum: i64 = 0;
    let mut dfs_count: i64 = 0;
    push_dfs(&mut nodes, 0, &mut s_top);

    while s_top != NONE_IDX {
        let cur = s_top;
        s_top = nodes[cur as usize].dfs_next;
        let w = nodes[cur as usize].weight;
        let e0 = nodes[cur as usize].e0;
        let e1 = nodes[cur as usize].e1;
        let e2 = nodes[cur as usize].e2;
        let e3 = nodes[cur as usize].e3;
        dfs_count += 1;
        dfs_sum = (dfs_sum + w * (dfs_count % 29 + 1)) % 1_000_000_007;
        push_dfs(&mut nodes, e3, &mut s_top);
        push_dfs(&mut nodes, e2, &mut s_top);
        push_dfs(&mut nodes, e1, &mut s_top);
        push_dfs(&mut nodes, e0, &mut s_top);
    }

    let t_done = Instant::now();
    let checksum = (bfs_sum * 1_000_003 + dfs_sum + bfs_count + dfs_count) % 1_000_000_007;
    println!(
        "RESULT checksum={} elapsed_ns={} build_ns={} traverse_ns={}",
        checksum,
        t_done.duration_since(t0).as_nanos(),
        t_built.duration_since(t0).as_nanos(),
        t_done.duration_since(t_built).as_nanos()
    );
}
