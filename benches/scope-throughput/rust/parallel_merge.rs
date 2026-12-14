use std::time::Instant;

const NONE_IDX: u32 = u32::MAX;

struct Node {
    #[allow(dead_code)]
    id: i64,
    weight: i64,
    next: u32,
    skip: u32,
    cross: u32,
    bfs_next: u32,
    vis: u8,
}

struct ShardSpec {
    id: i64,
    weight: i64,
    skip_back: i64,
}

#[inline]
fn mix64(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(13787848793156543929);
    x = (x ^ (x >> 27)).wrapping_mul(10723151780598845931);
    x ^ (x >> 31)
}

fn build_shard_specs(shard_id: i64, per_shard: i64) -> Vec<ShardSpec> {
    let mut specs = Vec::with_capacity(per_shard as usize);
    let base = shard_id * per_shard;
    for i in 0..per_shard {
        let mut h = ((base + i) as u64)
            .wrapping_mul(11400714819323198485)
            .wrapping_add(14695981039346656037);
        for _ in 0..4 {
            h = mix64(h);
        }
        let weight = (h % 997) as i64 + 1;
        let skip_back = ((h >> 16) % 3) as i64;
        specs.push(ShardSpec {
            id: base + i,
            weight,
            skip_back,
        });
    }
    specs
}

fn commit_shard(graph: &mut Vec<Node>, specs: &[ShardSpec]) -> (u32, u32, u32) {
    let per_shard = specs.len();
    let offset = graph.len() as u32;
    graph.push(Node {
        id: specs[0].id,
        weight: specs[0].weight,
        next: NONE_IDX,
        skip: NONE_IDX,
        cross: NONE_IDX,
        bfs_next: NONE_IDX,
        vis: 0,
    });
    let mut prev = offset;
    let mut mid = offset;
    let mut f5 = offset;
    let mut f17 = offset;
    let mut f61 = offset;
    for i in 1..per_shard {
        let sp = &specs[i];
        let target = match sp.skip_back {
            1 => f17,
            2 => f61,
            _ => f5,
        };
        let cur = offset + (i as u32);
        graph.push(Node {
            id: sp.id,
            weight: sp.weight,
            next: NONE_IDX,
            skip: target,
            cross: NONE_IDX,
            bfs_next: NONE_IDX,
            vis: 0,
        });
        graph[prev as usize].next = cur;
        if i == per_shard / 2 {
            mid = cur;
        }
        if i >= 5 {
            f5 = graph[f5 as usize].next;
        }
        if i >= 17 {
            f17 = graph[f17 as usize].next;
        }
        if i >= 61 {
            f61 = graph[f61 as usize].next;
        }
        prev = cur;
    }
    (offset, mid, prev)
}

#[inline]
fn enqueue_bfs(graph: &mut [Node], nb: u32, q_head: &mut u32, q_tail: &mut u32) {
    if nb != NONE_IDX && graph[nb as usize].vis == 0 {
        graph[nb as usize].vis = 1;
        graph[nb as usize].bfs_next = NONE_IDX;
        if *q_tail != NONE_IDX {
            graph[*q_tail as usize].bfs_next = nb;
            *q_tail = nb;
        } else {
            *q_head = nb;
            *q_tail = nb;
        }
    }
}

fn main() {
    let per_shard: i64 = 50_000;
    let total_nodes: usize = (per_shard * 4) as usize;
    let t0 = Instant::now();

    let (spec0, spec1, spec2, spec3) = std::thread::scope(|s| {
        let h0 = s.spawn(|| build_shard_specs(0, per_shard));
        let h1 = s.spawn(|| build_shard_specs(1, per_shard));
        let h2 = s.spawn(|| build_shard_specs(2, per_shard));
        let h3 = s.spawn(|| build_shard_specs(3, per_shard));
        (
            h0.join().unwrap(),
            h1.join().unwrap(),
            h2.join().unwrap(),
            h3.join().unwrap(),
        )
    });
    let t_parallel = Instant::now();

    let mut graph: Vec<Node> = Vec::with_capacity(total_nodes);
    let h0 = commit_shard(&mut graph, &spec0);
    let h1 = commit_shard(&mut graph, &spec1);
    let h2 = commit_shard(&mut graph, &spec2);
    let h3 = commit_shard(&mut graph, &spec3);

    graph[h0.2 as usize].next = h1.0;
    graph[h1.2 as usize].next = h2.0;
    graph[h2.2 as usize].next = h3.0;
    graph[h3.2 as usize].next = h0.0;
    graph[h0.1 as usize].cross = h2.1;
    graph[h1.1 as usize].cross = h3.1;
    graph[h2.1 as usize].cross = h0.1;
    graph[h3.1 as usize].cross = h1.1;
    let root = h0.0;
    let t_merged = Instant::now();

    let mut q_head: u32 = NONE_IDX;
    let mut q_tail: u32 = NONE_IDX;
    let mut bfs_sum: i64 = 0;
    let mut bfs_count: i64 = 0;
    enqueue_bfs(&mut graph, root, &mut q_head, &mut q_tail);

    while q_head != NONE_IDX {
        let cur = q_head;
        let next_q = graph[cur as usize].bfs_next;
        q_head = next_q;
        if q_head == NONE_IDX {
            q_tail = NONE_IDX;
        }
        let w = graph[cur as usize].weight;
        let e0 = graph[cur as usize].next;
        let e1 = graph[cur as usize].skip;
        let e2 = graph[cur as usize].cross;
        bfs_count += 1;
        bfs_sum = (bfs_sum + w * (bfs_count % 31 + 1)) % 1_000_000_007;
        enqueue_bfs(&mut graph, e0, &mut q_head, &mut q_tail);
        enqueue_bfs(&mut graph, e1, &mut q_head, &mut q_tail);
        enqueue_bfs(&mut graph, e2, &mut q_head, &mut q_tail);
    }

    let t_done = Instant::now();
    let checksum = (bfs_sum * 1009 + bfs_count) % 1_000_000_007;
    println!(
        "RESULT checksum={} elapsed_ns={} parallel_ns={} merge_ns={}",
        checksum,
        t_done.duration_since(t0).as_nanos(),
        t_parallel.duration_since(t0).as_nanos(),
        t_merged.duration_since(t_parallel).as_nanos()
    );
}
