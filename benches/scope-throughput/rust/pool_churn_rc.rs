use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

struct Entry {
    #[allow(dead_code)]
    id: i64,
    a: i64,
    b: i64,
    c: i64,
}

#[inline]
fn lcg(state: u64) -> u64 {
    state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407)
}

fn main() {
    let n_items: i64 = 50_000;
    let n_churn: i64 = 25_000;
    let t0 = Instant::now();

    let mut slots: Vec<Option<Rc<RefCell<Entry>>>> = Vec::with_capacity(n_items as usize);
    let mut weak_check: Vec<std::rc::Weak<RefCell<Entry>>> = Vec::with_capacity(n_items as usize);
    for i in 0..n_items {
        let rc = Rc::new(RefCell::new(Entry {
            id: i,
            a: i * 3 + 1,
            b: i * 5 + 7,
            c: i % 97,
        }));
        weak_check.push(Rc::downgrade(&rc));
        slots.push(Some(rc));
    }
    let t_built = Instant::now();

    let mut rng: u64 = 2463534242;
    let mut removed_sum: i64 = 0;
    let mut stale_none: i64 = 0;
    for i in 0..n_churn {
        rng = lcg(rng);
        let idx = ((rng >> 16) % (n_items as u64)) as i64;
        let old_weak = weak_check[idx as usize].clone();
        let rc = slots[idx as usize].take().expect("live entry");
        {
            let e = rc.borrow();
            removed_sum = (removed_sum + e.a + e.b + e.c) % 1_000_000_007;
        }
        drop(rc);
        assert!(old_weak.upgrade().is_none());
        stale_none += 1;
        let new_rc = Rc::new(RefCell::new(Entry {
            id: idx,
            a: i * 7 + 3,
            b: idx * 11 + 2,
            c: (i + idx) % 89,
        }));
        weak_check[idx as usize] = Rc::downgrade(&new_rc);
        slots[idx as usize] = Some(new_rc);
    }

    let mut live_sum: i64 = 0;
    let mut live_count: i64 = 0;
    for slot in &slots {
        if let Some(rc) = slot {
            let e = rc.borrow();
            live_sum = (live_sum + e.a + e.b + e.c) % 1_000_000_007;
            live_count += 1;
        }
    }

    let t_done = Instant::now();
    let checksum = (removed_sum * 1009 + live_sum + stale_none + live_count) % 1_000_000_007;
    println!(
        "RESULT checksum={} elapsed_ns={} build_ns={} churn_ns={}",
        checksum,
        t_done.duration_since(t0).as_nanos(),
        t_built.duration_since(t0).as_nanos(),
        t_done.duration_since(t_built).as_nanos()
    );
}
