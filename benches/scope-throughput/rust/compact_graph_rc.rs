use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

struct Node {
    #[allow(dead_code)]
    id: i64,
    weight: i64,
    e0: Option<Rc<RefCell<Node>>>,
    e1: Option<Rc<RefCell<Node>>>,
    e2: Option<Rc<RefCell<Node>>>,
    e3: Option<Rc<RefCell<Node>>>,
    bfs_next: Option<Rc<RefCell<Node>>>,
    dfs_next: Option<Rc<RefCell<Node>>>,
    vis: u8,
}

fn enqueue_bfs(
    nb_opt: &Option<Rc<RefCell<Node>>>,
    q_head: &mut Option<Rc<RefCell<Node>>>,
    q_tail: &mut Option<Rc<RefCell<Node>>>,
) {
    if let Some(nb) = nb_opt {
        let mut b = nb.borrow_mut();
        if b.vis == 0 {
            b.vis = 1;
            b.bfs_next = None;
            drop(b);
            if let Some(tail) = q_tail.as_ref() {
                tail.borrow_mut().bfs_next = Some(Rc::clone(nb));
                *q_tail = Some(Rc::clone(nb));
            } else {
                *q_head = Some(Rc::clone(nb));
                *q_tail = Some(Rc::clone(nb));
            }
        }
    }
}

fn push_dfs(nb_opt: &Option<Rc<RefCell<Node>>>, s_top: &mut Option<Rc<RefCell<Node>>>) {
    if let Some(nb) = nb_opt {
        let mut b = nb.borrow_mut();
        if b.vis == 1 {
            b.vis = 2;
            b.dfs_next = s_top.clone();
            drop(b);
            *s_top = Some(Rc::clone(nb));
        }
    }
}

fn main() {
    let n_nodes: usize = 200_000;
    let t0 = Instant::now();

    let first = Rc::new(RefCell::new(Node {
        id: 0,
        weight: 14,
        e0: None,
        e1: None,
        e2: None,
        e3: None,
        bfs_next: None,
        dfs_next: None,
        vis: 0,
    }));
    let mut all_nodes = Vec::with_capacity(n_nodes);
    all_nodes.push(Rc::clone(&first));

    let mut prev = Rc::clone(&first);
    let mut f7 = Rc::clone(&first);
    let mut f31 = Rc::clone(&first);
    let mut f127 = Rc::clone(&first);
    for i in 1..n_nodes {
        let ii = i as i64;
        let w = ((ii * 17 + 13) % 997) + 1;
        let cur = Rc::new(RefCell::new(Node {
            id: ii,
            weight: w,
            e0: None,
            e1: Some(Rc::clone(&f7)),
            e2: Some(Rc::clone(&f31)),
            e3: Some(Rc::clone(&f127)),
            bfs_next: None,
            dfs_next: None,
            vis: 0,
        }));
        all_nodes.push(Rc::clone(&cur));
        prev.borrow_mut().e0 = Some(Rc::clone(&cur));
        if i >= 7 {
            if i % 3 == 0 {
                f7.borrow_mut().e1 = Some(Rc::clone(&cur));
            }
            let nxt = f7.borrow().e0.as_ref().unwrap().clone();
            f7 = nxt;
        }
        if i >= 31 {
            if i % 5 == 0 {
                f31.borrow_mut().e2 = Some(Rc::clone(&cur));
            }
            let nxt = f31.borrow().e0.as_ref().unwrap().clone();
            f31 = nxt;
        }
        if i >= 127 {
            if i % 7 == 0 {
                f127.borrow_mut().e3 = Some(Rc::clone(&cur));
            }
            let nxt = f127.borrow().e0.as_ref().unwrap().clone();
            f127 = nxt;
        }
        prev = cur;
    }
    prev.borrow_mut().e0 = Some(Rc::clone(&first));
    let root = Some(Rc::clone(&first));
    let t_built = Instant::now();

    // Intrusive BFS
    let mut q_head: Option<Rc<RefCell<Node>>> = None;
    let mut q_tail: Option<Rc<RefCell<Node>>> = None;
    let mut bfs_sum: i64 = 0;
    let mut bfs_count: i64 = 0;
    enqueue_bfs(&root, &mut q_head, &mut q_tail);

    while let Some(cur) = q_head.take() {
        let (next, w, e0, e1, e2, e3) = {
            let b = cur.borrow();
            (
                b.bfs_next.clone(),
                b.weight,
                b.e0.clone(),
                b.e1.clone(),
                b.e2.clone(),
                b.e3.clone(),
            )
        };
        q_head = next;
        if q_head.is_none() {
            q_tail = None;
        }
        bfs_count += 1;
        bfs_sum = (bfs_sum + w * (bfs_count % 31 + 1)) % 1_000_000_007;
        enqueue_bfs(&e0, &mut q_head, &mut q_tail);
        enqueue_bfs(&e1, &mut q_head, &mut q_tail);
        enqueue_bfs(&e2, &mut q_head, &mut q_tail);
        enqueue_bfs(&e3, &mut q_head, &mut q_tail);
    }

    // Intrusive DFS
    let mut s_top: Option<Rc<RefCell<Node>>> = None;
    let mut dfs_sum: i64 = 0;
    let mut dfs_count: i64 = 0;
    push_dfs(&root, &mut s_top);

    while let Some(cur) = s_top.take() {
        let (next, w, e0, e1, e2, e3) = {
            let b = cur.borrow();
            (
                b.dfs_next.clone(),
                b.weight,
                b.e0.clone(),
                b.e1.clone(),
                b.e2.clone(),
                b.e3.clone(),
            )
        };
        s_top = next;
        dfs_count += 1;
        dfs_sum = (dfs_sum + w * (dfs_count % 29 + 1)) % 1_000_000_007;
        push_dfs(&e3, &mut s_top);
        push_dfs(&e2, &mut s_top);
        push_dfs(&e1, &mut s_top);
        push_dfs(&e0, &mut s_top);
    }

    // Break cycles for deterministic teardown
    for n in &all_nodes {
        let mut b = n.borrow_mut();
        b.e0 = None;
        b.e1 = None;
        b.e2 = None;
        b.e3 = None;
        b.bfs_next = None;
        b.dfs_next = None;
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
