// Cross-platform stackless async standard library primitives (`spec/async.md §9`).
//
// Provides cooperative timers (`now_ns`, `sleep_ms`, `sleep_ns`, `sleep_until_ns`),
// zero-heap synchronization (`Signal`, `Limit`, `Permit`), bounded channels (`Chan<T>`),
// dynamic structured task sets (`TaskSet<@s, T>`), combinators (`try_join`, `timeout_ms`,
// `timeout_ns`), and suspend-safe mutexes (`task.Mutex<T>`).

import std.time;

// Returns the current monotonic timestamp in nanoseconds.
pub fn now_ns() -> u64 {
    return time.monotonic_ns();
}

// Suspends cooperatively until monotonic time reaches `deadline_ns`.
// Backed by the runtime timer min-heap and timed condvar sleep (zero polling).
pub fn sleep_until_ns(deadline_ns: u64) {
    async_sleep_until(deadline_ns);
}

// Suspends cooperatively for at least `ns` nanoseconds.
pub fn sleep_ns(ns: u64) {
    let deadline = time.monotonic_ns() + ns;
    sleep_until_ns(deadline);
}

// Suspends cooperatively for at least `ms` milliseconds.
pub fn sleep_ms(ms: u64) {
    sleep_ns(ms * 1000000u64);
}

// Alias for `sleep_ms`.
pub fn sleep(ms: u64) {
    sleep_ms(ms);
}

// Alias for `sleep_until_ns`.
pub fn sleep_until(deadline_ns: u64) {
    sleep_until_ns(deadline_ns);
}

// One-shot sticky signal (`spec/async.md §9`).
// After `fire()`, all waiting and subsequent `wait()` calls complete.
pub struct Signal {
    fired: AtomicI32;
}

impl Signal {
    pub fn new() -> Signal {
        return Signal {
            fired: AtomicI32.new(0),
        };
    }

    pub fn fire(self^) {
        atomic_store_ordered(self.fired^, 1, MemoryOrder.Release);
        async_wake_i32(self.fired^, true);
    }

    pub fn is_fired(self^) -> bool {
        return atomic_load_ordered(self.fired^, MemoryOrder.Acquire) != 0;
    }

    pub fn wait(self^) {
        while atomic_load_ordered(self.fired^, MemoryOrder.Acquire) == 0 {
            async_wait_i32(self.fired^, 0);
        }
    }
}

// Business-level concurrency limiter (`spec/async.md §9`).
// `take()` acquires a `Permit<@l>` whose `Drop` automatically returns the slot.
// Cancellation while waiting never leaks a permit or drops a wakeup.
pub struct Limit {
    avail: AtomicI64;
}

pub struct Permit<@l> {
    limit: Limit^l;
}

impl<@l> Drop for Permit<@l> {
    fn drop(self~) {
        let _ = atomic_fetch_add_ordered(self.limit.avail^, 1i64, MemoryOrder.Release);
        async_wake_i64(self.limit.avail^, false);
    }
}

impl Limit {
    pub fn new(n: i64) -> Limit {
        let init = if n > 0i64 { n } else { 0i64 };
        return Limit {
            avail: AtomicI64.new(init),
        };
    }

    pub fn available(self^) -> i64 {
        return atomic_load_ordered(self.avail^, MemoryOrder.Acquire);
    }

    pub fn try_take<@l>(self^l) -> Option<Permit<@l>> {
        loop {
            let cur = atomic_load_ordered(self.avail^, MemoryOrder.Acquire);
            if cur <= 0i64 {
                return Option.None();
            }
            let (_, ok) = atomic_compare_exchange_ordered(
                self.avail^,
                cur,
                cur - 1i64,
                MemoryOrder.AcqRel,
                MemoryOrder.Acquire,
            );
            if ok {
                return Option.Some(Permit { limit: self });
            }
        }
    }

    pub fn take<@l>(self^l) -> Permit<@l> {
        var acquired: bool = false;
        defer {
            if !acquired {
                async_wake_i64(self.avail^, false);
            }
        }
        loop {
            match self.try_take() {
                Option.Some(p) => {
                    acquired = true;
                    return p;
                }
                Option.None() => {
                    async_wait_i64(self.avail^, 0i64);
                }
            }
        }
    }
}

struct ChanSlot<T> {
    seq: AtomicI64;
    val: Option<T>;
    _pad: [i64; 5];
}

enum SendStep<T> {
    Sent,
    Full(T),
    Closed(T),
}

enum RecvStep<T> {
    Item(T),
    Empty,
    Closed,
}

// Bounded lock-free MPMC channel (`spec/async.md §9`).
// Backed by a cache-line-padded Vyukov bounded ring buffer using `2*pos` / `2*pos + 1`
// sequence turns (supporting every exact capacity `cap >= 1`), with `CLOSED_BIT` in
// `enq_pos`, coalesced `NOTIFIED_BIT` wakeups in `recv_waiters`/`send_waiters`, and a
// zero-lock synchronous fast path split from the wake-driven slow path.
// Direct `recv()` never removes an item before a suspension point, so losing arms in
// `select` never steal messages (`spec/async.md §7.6`).
pub struct Chan<T> {
    slots: Vec<ChanSlot<T>>;
    cap: i64;
    mask: i64;
    is_pow2: bool;
    _pad0: [i64; 3];
    enq_pos: AtomicI64;
    _pad1: [i64; 7];
    deq_pos: AtomicI64;
    _pad2: [i64; 7];
    recv_waiters: AtomicI64;
    recv_epoch: AtomicI32;
    _pad3: [i64; 6];
    send_waiters: AtomicI64;
    send_epoch: AtomicI32;
    _pad4: [i64; 6];
}

impl<T> Chan<T> {
    pub fn new(capacity: i64) -> Chan<T> {
        let cap = if capacity > 0i64 { capacity } else { 1i64 };
        let is_pow2 = (cap & (cap - 1i64)) == 0i64;
        let mask = if is_pow2 { cap - 1i64 } else { 0i64 };
        var slots: Vec<ChanSlot<T>> = Vec.new();
        let _ = slots.reserve(cap);
        var i: i64 = 0i64;
        while i < cap {
            slots.push(ChanSlot {
                seq: AtomicI64.new(i * 2i64),
                val: Option.None(),
                _pad: [0i64, 0i64, 0i64, 0i64, 0i64],
            });
            i += 1i64;
        }
        return Chan {
            slots: slots,
            cap: cap,
            mask: mask,
            is_pow2: is_pow2,
            _pad0: [0i64, 0i64, 0i64],
            enq_pos: AtomicI64.new(0i64),
            _pad1: [0i64, 0i64, 0i64, 0i64, 0i64, 0i64, 0i64],
            deq_pos: AtomicI64.new(0i64),
            _pad2: [0i64, 0i64, 0i64, 0i64, 0i64, 0i64, 0i64],
            recv_waiters: AtomicI64.new(0i64),
            recv_epoch: AtomicI32.new(0),
            _pad3: [0i64, 0i64, 0i64, 0i64, 0i64, 0i64],
            send_waiters: AtomicI64.new(0i64),
            send_epoch: AtomicI32.new(0),
            _pad4: [0i64, 0i64, 0i64, 0i64, 0i64, 0i64],
        };
    }

    // Coalesced wake: sets NOTIFIED_BIT (1 << 32) on `recv_waiters` once until a
    // waiter wakes and clears it, preventing redundant park-bucket wakes during bursts.
    fn wake_recv_one(self^) {
        var cur = atomic_load_ordered(self.recv_waiters^, MemoryOrder.Acquire);
        loop {
            let cnt = cur & 1073741823i64;
            if cnt == 0i64 || (cur & 4294967296i64) != 0i64 {
                return;
            }
            let (actual, ok) = atomic_compare_exchange_ordered(
                self.recv_waiters^,
                cur,
                cur | 4294967296i64,
                MemoryOrder.AcqRel,
                MemoryOrder.Acquire,
            );
            if ok {
                let _ = atomic_fetch_add_ordered(self.recv_epoch^, 1, MemoryOrder.SeqCst);
                async_wake_i32(self.recv_epoch^, false);
                return;
            }
            cur = actual;
        }
    }

    fn wake_send_one(self^) {
        var cur = atomic_load_ordered(self.send_waiters^, MemoryOrder.Acquire);
        loop {
            let cnt = cur & 1073741823i64;
            if cnt == 0i64 || (cur & 4294967296i64) != 0i64 {
                return;
            }
            let (actual, ok) = atomic_compare_exchange_ordered(
                self.send_waiters^,
                cur,
                cur | 4294967296i64,
                MemoryOrder.AcqRel,
                MemoryOrder.Acquire,
            );
            if ok {
                let _ = atomic_fetch_add_ordered(self.send_epoch^, 1, MemoryOrder.SeqCst);
                async_wake_i32(self.send_epoch^, false);
                return;
            }
            cur = actual;
        }
    }

    // Registers (if `!waiting`) and clears NOTIFIED_BIT in one SeqCst CAS.
    // Must be called AFTER loading `recv_epoch` so any subsequent wake that sets
    // NOTIFIED_BIT is guaranteed to advance `recv_epoch` past the snapshot.
    fn arm_recv_waiter(self^, waiting: bool) {
        var cur = atomic_load_ordered(self.recv_waiters^, MemoryOrder.Acquire);
        loop {
            let cnt = cur & 1073741823i64;
            let next = if waiting { cnt } else { cnt + 1i64 };
            let (actual, ok) = atomic_compare_exchange_ordered(
                self.recv_waiters^,
                cur,
                next,
                MemoryOrder.SeqCst,
                MemoryOrder.Acquire,
            );
            if ok {
                return;
            }
            cur = actual;
        }
    }

    fn arm_send_waiter(self^, waiting: bool) {
        var cur = atomic_load_ordered(self.send_waiters^, MemoryOrder.Acquire);
        loop {
            let cnt = cur & 1073741823i64;
            let next = if waiting { cnt } else { cnt + 1i64 };
            let (actual, ok) = atomic_compare_exchange_ordered(
                self.send_waiters^,
                cur,
                next,
                MemoryOrder.SeqCst,
                MemoryOrder.Acquire,
            );
            if ok {
                return;
            }
            cur = actual;
        }
    }

    fn unreg_recv_waiter(self^) -> i64 {
        var cur = atomic_load_ordered(self.recv_waiters^, MemoryOrder.Acquire);
        loop {
            let cnt = cur & 1073741823i64;
            let next = if cnt > 0i64 { cnt - 1i64 } else { 0i64 };
            let (actual, ok) = atomic_compare_exchange_ordered(
                self.recv_waiters^,
                cur,
                next,
                MemoryOrder.SeqCst,
                MemoryOrder.Acquire,
            );
            if ok {
                return next;
            }
            cur = actual;
        }
    }

    fn unreg_send_waiter(self^) -> i64 {
        var cur = atomic_load_ordered(self.send_waiters^, MemoryOrder.Acquire);
        loop {
            let cnt = cur & 1073741823i64;
            let next = if cnt > 0i64 { cnt - 1i64 } else { 0i64 };
            let (actual, ok) = atomic_compare_exchange_ordered(
                self.send_waiters^,
                cur,
                next,
                MemoryOrder.SeqCst,
                MemoryOrder.Acquire,
            );
            if ok {
                return next;
            }
            cur = actual;
        }
    }

    fn try_send_fast(self^, val: T) -> SendStep<T> {
        var pos = atomic_load_ordered(self.enq_pos^, MemoryOrder.Relaxed);
        loop {
            if (pos & 4611686018427387904i64) != 0i64 {
                return SendStep.Closed(val);
            }
            let idx = if self.is_pow2 { pos & self.mask } else { pos % self.cap };
            unsafe {
                let vp: Vec<ChanSlot<T>>^& = self.slots.^&;
                let vm: Vec<ChanSlot<T>>~& = vp.cast_mut();
                let slot = vm.*.at_mut(idx);
                let seq = atomic_load_ordered(slot.seq^, MemoryOrder.Acquire);
                let expected = pos * 2i64;
                let diff = seq - expected;
                if diff == 0i64 {
                    let (actual, ok) = atomic_compare_exchange_ordered(
                        self.enq_pos^,
                        pos,
                        pos + 1i64,
                        MemoryOrder.SeqCst,
                        MemoryOrder.Relaxed,
                    );
                    if ok {
                        let _ = replace(slot.val, Option.Some(val));
                        atomic_store_ordered(slot.seq^, expected + 1i64, MemoryOrder.Release);
                        let rw = atomic_load_ordered(self.recv_waiters^, MemoryOrder.Acquire);
                        if rw > 0i64 && (rw & 4294967296i64) == 0i64 {
                            self.wake_recv_one();
                        }
                        return SendStep.Sent();
                    }
                    pos = actual;
                } else if diff < 0i64 {
                    return SendStep.Full(val);
                } else {
                    pos = atomic_load_ordered(self.enq_pos^, MemoryOrder.Relaxed);
                }
            }
        }
    }

    fn try_recv_fast(self^) -> RecvStep<T> {
        var pos = atomic_load_ordered(self.deq_pos^, MemoryOrder.Relaxed);
        loop {
            let idx = if self.is_pow2 { pos & self.mask } else { pos % self.cap };
            unsafe {
                let vp: Vec<ChanSlot<T>>^& = self.slots.^&;
                let vm: Vec<ChanSlot<T>>~& = vp.cast_mut();
                let slot = vm.*.at_mut(idx);
                let seq = atomic_load_ordered(slot.seq^, MemoryOrder.Acquire);
                let expected = pos * 2i64 + 1i64;
                let diff = seq - expected;
                if diff == 0i64 {
                    let (actual, ok) = atomic_compare_exchange_ordered(
                        self.deq_pos^,
                        pos,
                        pos + 1i64,
                        MemoryOrder.SeqCst,
                        MemoryOrder.Relaxed,
                    );
                    if ok {
                        let out = replace(slot.val, Option.None());
                        let next_seq = (pos + self.cap) * 2i64;
                        atomic_store_ordered(slot.seq^, next_seq, MemoryOrder.Release);
                        let sw = atomic_load_ordered(self.send_waiters^, MemoryOrder.Acquire);
                        if sw > 0i64 && (sw & 4294967296i64) == 0i64 {
                            self.wake_send_one();
                        }
                        match out {
                            Option.Some(v) => { return RecvStep.Item(v); }
                            Option.None() => { return RecvStep.Closed(); }
                        }
                    }
                    pos = actual;
                } else if diff < 0i64 {
                    let e_raw = atomic_load_ordered(self.enq_pos^, MemoryOrder.Acquire);
                    if (e_raw & 4611686018427387904i64) != 0i64 {
                        let e_pos = e_raw & 4611686018427387903i64;
                        if e_pos <= pos {
                            return RecvStep.Closed();
                        }
                    }
                    return RecvStep.Empty();
                } else {
                    pos = atomic_load_ordered(self.deq_pos^, MemoryOrder.Relaxed);
                }
            }
        }
    }

    fn send_slow(self^, val: T) -> bool {
        var pending: Option<T> = Option.Some(val);
        var waiting: bool = false;
        defer {
            if waiting {
                let _ = self.unreg_send_waiter();
                let _ = atomic_fetch_add_ordered(self.send_epoch^, 1, MemoryOrder.SeqCst);
                async_wake_i32(self.send_epoch^, false);
            }
        }
        loop {
            let ep = atomic_load_ordered(self.send_epoch^, MemoryOrder.Acquire);
            self.arm_send_waiter(waiting);
            waiting = true;
            var cur: Option<T> = Option.None();
            swap(pending, cur);
            match cur {
                Option.Some(v) => {
                    match self.try_send_fast(v) {
                        SendStep.Sent() => {
                            let rem = self.unreg_send_waiter();
                            waiting = false;
                            if rem > 0i64 {
                                let e_pos = atomic_load_ordered(self.enq_pos^, MemoryOrder.Acquire) & 4611686018427387903i64;
                                let d_pos = atomic_load_ordered(self.deq_pos^, MemoryOrder.Acquire);
                                if e_pos - d_pos < self.cap {
                                    self.wake_send_one();
                                }
                            }
                            return true;
                        }
                        SendStep.Closed(_) => {
                            let _ = self.unreg_send_waiter();
                            waiting = false;
                            return false;
                        }
                        SendStep.Full(back) => {
                            pending = Option.Some(back);
                            let e_raw = atomic_load_ordered(self.enq_pos^, MemoryOrder.Acquire);
                            if (e_raw & 4611686018427387904i64) != 0i64 {
                                let _ = self.unreg_send_waiter();
                                waiting = false;
                                return false;
                            }
                            let e_pos = e_raw & 4611686018427387903i64;
                            let d_pos = atomic_load_ordered(self.deq_pos^, MemoryOrder.Acquire);
                            if e_pos - d_pos >= self.cap {
                                async_wait_i32(self.send_epoch^, ep);
                            }
                        }
                    }
                }
                Option.None() => {
                    let _ = self.unreg_send_waiter();
                    waiting = false;
                    return false;
                }
            }
        }
    }

    fn recv_slow(self^) -> Option<T> {
        var waiting: bool = false;
        defer {
            if waiting {
                let _ = self.unreg_recv_waiter();
                let _ = atomic_fetch_add_ordered(self.recv_epoch^, 1, MemoryOrder.SeqCst);
                async_wake_i32(self.recv_epoch^, false);
            }
        }
        loop {
            let ep = atomic_load_ordered(self.recv_epoch^, MemoryOrder.Acquire);
            self.arm_recv_waiter(waiting);
            waiting = true;
            match self.try_recv_fast() {
                RecvStep.Item(v) => {
                    let rem = self.unreg_recv_waiter();
                    waiting = false;
                    if rem > 0i64 {
                        let e_pos = atomic_load_ordered(self.enq_pos^, MemoryOrder.Acquire) & 4611686018427387903i64;
                        let d_pos = atomic_load_ordered(self.deq_pos^, MemoryOrder.Acquire);
                        if e_pos > d_pos {
                            self.wake_recv_one();
                        }
                    }
                    return Option.Some(v);
                }
                RecvStep.Closed() => {
                    let _ = self.unreg_recv_waiter();
                    waiting = false;
                    return Option.None();
                }
                RecvStep.Empty() => {
                    let e_raw = atomic_load_ordered(self.enq_pos^, MemoryOrder.Acquire);
                    let e_pos = e_raw & 4611686018427387903i64;
                    let d_pos = atomic_load_ordered(self.deq_pos^, MemoryOrder.Acquire);
                    if e_pos <= d_pos {
                        if (e_raw & 4611686018427387904i64) != 0i64 {
                            let _ = self.unreg_recv_waiter();
                            waiting = false;
                            return Option.None();
                        }
                        async_wait_i32(self.recv_epoch^, ep);
                    }
                }
            }
        }
    }

    // Attempts to enqueue `val` without suspending.
    // Returns `Option.None` on success, or `Option.Some(val)` if full or closed.
    pub fn try_send(self^, val: T) -> Option<T> {
        match self.try_send_fast(val) {
            SendStep.Sent() => { return Option.None(); }
            SendStep.Full(v) => { return Option.Some(v); }
            SendStep.Closed(v) => { return Option.Some(v); }
        }
    }

    // Sends `val`, parking while the buffer is full.
    // Returns `true` if delivered, `false` if the channel is closed.
    pub fn send(self^, val: T) -> bool {
        match self.try_send_fast(val) {
            SendStep.Sent() => { return true; }
            SendStep.Closed(_) => { return false; }
            SendStep.Full(back) => { return self.send_slow(back); }
        }
    }

    // Attempts to dequeue an item without suspending.
    pub fn try_recv(self^) -> Option<T> {
        match self.try_recv_fast() {
            RecvStep.Item(v) => { return Option.Some(v); }
            RecvStep.Empty() => { return Option.None(); }
            RecvStep.Closed() => { return Option.None(); }
        }
    }

    // Receives the next item, parking while empty and open.
    // Returns `Option.None` when the channel is closed and empty.
    pub fn recv(self^) -> Option<T> {
        match self.try_recv_fast() {
            RecvStep.Item(v) => { return Option.Some(v); }
            RecvStep.Closed() => { return Option.None(); }
            RecvStep.Empty() => { return self.recv_slow(); }
        }
    }

    // Closes the channel; pending receivers drain remaining buffered items then observe `None`.
    pub fn close(self^) {
        var cur = atomic_load_ordered(self.enq_pos^, MemoryOrder.Acquire);
        loop {
            if (cur & 4611686018427387904i64) != 0i64 {
                break;
            }
            let (actual, ok) = atomic_compare_exchange_ordered(
                self.enq_pos^,
                cur,
                cur | 4611686018427387904i64,
                MemoryOrder.SeqCst,
                MemoryOrder.Acquire,
            );
            if ok {
                break;
            }
            cur = actual;
        }
        let _ = atomic_fetch_add_ordered(self.recv_epoch^, 1, MemoryOrder.SeqCst);
        let _ = atomic_fetch_add_ordered(self.send_epoch^, 1, MemoryOrder.SeqCst);
        async_wake_i32(self.recv_epoch^, true);
        async_wake_i32(self.send_epoch^, true);
    }

    pub fn is_closed(self^) -> bool {
        return (atomic_load_ordered(self.enq_pos^, MemoryOrder.Acquire) & 4611686018427387904i64) != 0i64;
    }

    pub fn len(self^) -> i64 {
        let e = atomic_load_ordered(self.enq_pos^, MemoryOrder.Acquire) & 4611686018427387903i64;
        let d = atomic_load_ordered(self.deq_pos^, MemoryOrder.Acquire);
        let diff = e - d;
        if diff < 0i64 {
            return 0i64;
        }
        if diff > self.cap {
            return self.cap;
        }
        return diff;
    }
}

// Dynamic collection of structured child task handles (`spec/async.md §9`).
// `next()` returns completed task results in completion order; dropping the set
// drops all remaining task handles (cancelling/waiting per scope rules).
pub struct TaskSet<@s, T> {
    tasks: Vec<Task<@s, T>>;
}

impl<@s, T> TaskSet<@s, T> {
    pub fn new() -> TaskSet<@s, T> {
        return TaskSet {
            tasks: Vec.new(),
        };
    }

    pub fn len(self^) -> i64 {
        return self.tasks.len();
    }

    pub fn is_empty(self^) -> bool {
        return self.tasks.len() == 0i64;
    }

    pub fn add(self~, t: Task<@s, T>) {
        self.tasks.push(t);
    }

    // Waits for any task in the set to finish, removes it only when consuming its
    // completed result, and returns `Option.None` when the set is empty.
    pub fn next(self~) -> Option<T> {
        if self.tasks.len() == 0i64 {
            return Option.None();
        }
        loop {
            let ep = ep_blk: { task_scope_epoch(self.tasks.at(0i64)) };
            var i: i64 = 0i64;
            let n = len_blk: { self.tasks.len() };
            while i < n {
                let ready = chk: { self.tasks.at(i).is_ready() };
                if ready {
                    let last = n - 1i64;
                    if i == last {
                        match self.tasks.pop() {
                            Option.Some(t) => { return Option.Some(t.wait()); }
                            Option.None() => { return Option.None(); }
                        }
                    } else {
                        match self.tasks.pop() {
                            Option.Some(tail) => {
                                let slot = self.tasks.at_mut(i);
                                let ready_task = replace(slot.*, tail);
                                return Option.Some(ready_task.wait());
                            }
                            Option.None() => { return Option.None(); }
                        }
                    }
                }
                i += 1i64;
            }
            wait_blk: { async_wait_task_scope(self.tasks.at(0i64), ep); }
        }
    }

    // Requests cancellation on all remaining tasks and waits for each to quiesce.
    pub fn cancel_all(self~) {
        loop {
            match self.tasks.pop() {
                Option.Some(t) => {
                    let _ = t.cancel();
                }
                Option.None() => { break; }
            }
        }
    }
}

// Races `f()` against a relative deadline in nanoseconds (`spec/async.md §9`).
// The timer arm is listed first so expiration wins deterministically; returns `None`
// on timeout after cancelling and draining `f()`.
pub fn timeout_ns<T, F: FnOnce() -> T>(ns: u64, f: F) -> Option<T> {
    let deadline = time.monotonic_ns() + ns;
    return select {
        _ = sleep_until_ns(deadline) => Option.None(),
        v = f() => Option.Some(v),
    };
}

// Races `f()` against a relative deadline in milliseconds (`spec/async.md §9`).
pub fn timeout_ms<T, F: FnOnce() -> T>(ms: u64, f: F) -> Option<T> {
    return timeout_ns(ms * 1000000u64, f);
}

// Alias for `timeout_ms`.
pub fn timeout<T, F: FnOnce() -> T>(ms: u64, f: F) -> Option<T> {
    return timeout_ms(ms, f);
}

// Runs two fallible operations concurrently (`spec/async.md §9`).
// Keeps an earlier success alive until the sibling finishes; on the first observed
// error, cancels the sibling and waits for its cleanup before returning the error.
pub fn try_join<A, B, E, FA: FnOnce() -> A!E, FB: FnOnce() -> B!E>(fa: FA, fb: FB) -> (A, B)!E {
    var ta = go { fa() };
    var tb = go { fb() };
    loop {
        let ep = task_scope_epoch(ta^);
        if ta.is_ready() {
            match ta.wait() {
                .ok(a) => {
                    match tb.wait() {
                        .ok(b) => { return .ok((a, b)); }
                        .err(e) => { return .err(e); }
                    }
                }
                .err(e) => {
                    let _ = tb.cancel();
                    return .err(e);
                }
            }
        }
        if tb.is_ready() {
            match tb.wait() {
                .ok(b) => {
                    match ta.wait() {
                        .ok(a) => { return .ok((a, b)); }
                        .err(e) => { return .err(e); }
                    }
                }
                .err(e) => {
                    let _ = ta.cancel();
                    return .err(e);
                }
            }
        }
        async_wait_task_scope(ta^, ep);
    }
}

// Non-generic RAII release token for `task.Mutex<T>`.
struct AsyncLockRelease<@m> {
    locked: AtomicI32^m;
}

impl<@m> Drop for AsyncLockRelease<@m> {
    fn drop(self~) {
        atomic_store_ordered(self.locked, 0, MemoryOrder.Release);
        async_wake_i32(self.locked, false);
    }
}

// Suspend-safe async mutex (`spec/async.md §9`, `task.Mutex<T>`).
// Unlike the synchronous OS `Mutex`, `task.MutexGuard<@m, T>` is NOT `SyncOnly`
// and may be held across suspension points.
pub struct Mutex<T> {
    locked: AtomicI32;
    data: T;
}

pub struct MutexGuard<@m, T> {
    release: AsyncLockRelease<@m>;
    data: T^m;
}

impl<@m, T> MutexGuard<@m, T> {
    pub fn get(self^) -> T^ {
        return self.data;
    }

    pub fn get_mut(self~) -> T~ {
        unsafe {
            let p: T^& = self.data.*.^&;
            let mp: T~& = p.cast_mut();
            return mp.*~;
        }
    }
}

impl<T> Mutex<T> {
    pub fn new(value: T) -> Mutex<T> {
        return Mutex {
            locked: AtomicI32.new(0),
            data: value,
        };
    }

    pub fn try_lock<@m>(self^m) -> Option<MutexGuard<@m, T>> {
        let (_, ok) = atomic_compare_exchange_ordered(
            self.locked^,
            0,
            1,
            MemoryOrder.Acquire,
            MemoryOrder.Relaxed,
        );
        if ok {
            return Option.Some(MutexGuard {
                release: AsyncLockRelease { locked: self.locked^ },
                data: self.data^,
            });
        }
        return Option.None();
    }

    pub fn lock<@m>(self^m) -> MutexGuard<@m, T> {
        var locked: bool = false;
        defer {
            if !locked {
                async_wake_i32(self.locked^, false);
            }
        }
        loop {
            match self.try_lock() {
                Option.Some(g) => {
                    locked = true;
                    return g;
                }
                Option.None() => {
                    async_wait_i32(self.locked^, 1);
                }
            }
        }
    }
}
