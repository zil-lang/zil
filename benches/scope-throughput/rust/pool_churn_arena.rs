use std::time::Instant;

struct Entry {
    #[allow(dead_code)]
    id: i64,
    a: i64,
    b: i64,
    c: i64,
}

#[derive(Clone, Copy)]
struct GenKey {
    index: u32,
    gen: u32,
}

struct Slot {
    gen: u32,
    value: Option<Entry>,
}

struct GenPool {
    slots: Vec<Slot>,
    free: Vec<u32>,
    len: usize,
}

impl GenPool {
    fn new() -> Self {
        Self { slots: Vec::new(), free: Vec::new(), len: 0 }
    }
    fn put(&mut self, val: Entry) -> GenKey {
        self.len += 1;
        if let Some(idx) = self.free.pop() {
            let slot = &mut self.slots[idx as usize];
            slot.value = Some(val);
            GenKey { index: idx, gen: slot.gen }
        } else {
            let idx = self.slots.len() as u32;
            self.slots.push(Slot { gen: 1, value: Some(val) });
            GenKey { index: idx, gen: 1 }
        }
    }
    fn get(&self, k: GenKey) -> Option<&Entry> {
        let slot = self.slots.get(k.index as usize)?;
        if slot.gen == k.gen { slot.value.as_ref() } else { None }
    }
    fn remove(&mut self, k: GenKey) -> Option<Entry> {
        let slot = self.slots.get_mut(k.index as usize)?;
        if slot.gen != k.gen { return None; }
        let val = slot.value.take()?;
        slot.gen = slot.gen.wrapping_add(1);
        self.free.push(k.index);
        self.len -= 1;
        Some(val)
    }
}

#[inline]
fn lcg(state: u64) -> u64 {
    state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407)
}

fn main() {
    let n_items: i64 = 50_000;
    let n_churn: i64 = 25_000;
    let t0 = Instant::now();

    let mut pool = GenPool::new();
    let mut keys: Vec<GenKey> = Vec::with_capacity(n_items as usize);
    for i in 0..n_items {
        keys.push(pool.put(Entry { id: i, a: i * 3 + 1, b: i * 5 + 7, c: i % 97 }));
    }
    let t_built = Instant::now();

    let mut rng: u64 = 2463534242;
    let mut removed_sum: i64 = 0;
    let mut stale_none: i64 = 0;
    for i in 0..n_churn {
        rng = lcg(rng);
        let idx = ((rng >> 16) % (n_items as u64)) as i64;
        let old_k = keys[idx as usize];
        let e = pool.remove(old_k).expect("live key");
        removed_sum = (removed_sum + e.a + e.b + e.c) % 1_000_000_007;
        assert!(pool.get(old_k).is_none());
        stale_none += 1;
        keys[idx as usize] = pool.put(Entry {
            id: idx,
            a: i * 7 + 3,
            b: idx * 11 + 2,
            c: (i + idx) % 89,
        });
    }

    let mut live_sum: i64 = 0;
    for i in 0..n_items {
        let e = pool.get(keys[i as usize]).expect("live key");
        live_sum = (live_sum + e.a + e.b + e.c) % 1_000_000_007;
    }

    let t_done = Instant::now();
    let checksum = (removed_sum * 1009 + live_sum + stale_none + pool.len as i64) % 1_000_000_007;
    println!(
        "RESULT checksum={} elapsed_ns={} build_ns={} churn_ns={}",
        checksum,
        t_done.duration_since(t0).as_nanos(),
        t_built.duration_since(t0).as_nanos(),
        t_done.duration_since(t_built).as_nanos()
    );
}
