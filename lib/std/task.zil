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
// Responds to cancellation on every suspension point.
pub fn sleep_until_ns(deadline_ns: u64) {
    while time.monotonic_ns() < deadline_ns {
        yield_now();
    }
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
    }

    pub fn is_fired(self^) -> bool {
        return atomic_load_ordered(self.fired^, MemoryOrder.Acquire) != 0;
    }

    pub fn wait(self^) {
        while atomic_load_ordered(self.fired^, MemoryOrder.Acquire) == 0 {
            yield_now();
        }
    }
}

// Business-level concurrency limiter (`spec/async.md §9`).
// `take()` acquires a `Permit<@l>` whose `Drop` automatically returns the slot.
// Cancellation while waiting never leaks a permit.
pub struct Limit {
    avail: AtomicI64;
}

pub struct Permit<@l> {
    limit: Limit^l;
}

impl<@l> Drop for Permit<@l> {
    fn drop(self~) {
        let _ = atomic_fetch_add_ordered(self.limit.avail^, 1i64, MemoryOrder.Release);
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
        loop {
            match self.try_take() {
                Option.Some(p) => { return p; }
                Option.None() => { yield_now(); }
            }
        }
    }
}

struct ChanState<T> {
    inbox: Vec<T>;
    outbox: Vec<T>;
    cap: i64;
    closed: bool;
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

// Bounded MPMC channel (`spec/async.md §9`).
// Full `send` waits cooperatively; `recv` returns `None` once closed and drained.
// Direct `recv()` never removes an item before a suspension point, so losing
// arms in `select` never steal messages (`spec/async.md §7.6`).
pub struct Chan<T> {
    locked: AtomicI32;
    state: ChanState<T>;
}

impl<T> Chan<T> {
    pub fn new(capacity: i64) -> Chan<T> {
        let cap = if capacity > 0i64 { capacity } else { 1i64 };
        return Chan {
            locked: AtomicI32.new(0),
            state: ChanState {
                inbox: Vec.new(),
                outbox: Vec.new(),
                cap: cap,
                closed: false,
            },
        };
    }

    fn spin_lock(self^) {
        loop {
            let (_, ok) = atomic_compare_exchange_ordered(
                self.locked^,
                0,
                1,
                MemoryOrder.Acquire,
                MemoryOrder.Relaxed,
            );
            if ok {
                return;
            }
        }
    }

    fn spin_unlock(self^) {
        atomic_store_ordered(self.locked^, 0, MemoryOrder.Release);
    }

    fn try_send_step(self^, val: T) -> SendStep<T> {
        self.spin_lock();
        unsafe {
            let p: ChanState<T>^& = self.state.^&;
            let st: ChanState<T>~& = p.cast_mut();
            if st.*.closed {
                self.spin_unlock();
                return SendStep.Closed(val);
            }
            let len = st.*.inbox.len() + st.*.outbox.len();
            if len >= st.*.cap {
                self.spin_unlock();
                return SendStep.Full(val);
            }
            st.*.inbox.push(val);
        }
        self.spin_unlock();
        return SendStep.Sent();
    }

    fn try_recv_step(self^) -> RecvStep<T> {
        self.spin_lock();
        unsafe {
            let p: ChanState<T>^& = self.state.^&;
            let st: ChanState<T>~& = p.cast_mut();
            if st.*.outbox.len() == 0i64 {
                while st.*.inbox.len() > 0i64 {
                    match st.*.inbox.pop() {
                        Option.Some(v) => { st.*.outbox.push(v); }
                        Option.None() => { break; }
                    }
                }
            }
            match st.*.outbox.pop() {
                Option.Some(v) => {
                    self.spin_unlock();
                    return RecvStep.Item(v);
                }
                Option.None() => {
                    let is_closed = st.*.closed;
                    self.spin_unlock();
                    if is_closed {
                        return RecvStep.Closed();
                    }
                    return RecvStep.Empty();
                }
            }
        }
    }

    // Attempts to enqueue `val` without suspending.
    // Returns `Option.None` on success, or `Option.Some(val)` if full or closed.
    pub fn try_send(self^, val: T) -> Option<T> {
        match self.try_send_step(val) {
            SendStep.Sent() => { return Option.None(); }
            SendStep.Full(v) => { return Option.Some(v); }
            SendStep.Closed(v) => { return Option.Some(v); }
        }
    }

    // Sends `val`, suspending while the buffer is full.
    // Returns `true` if delivered, `false` if the channel is closed.
    pub fn send(self^, val: T) -> bool {
        var pending: Option<T> = Option.Some(val);
        loop {
            var cur: Option<T> = Option.None();
            swap(pending, cur);
            match cur {
                Option.Some(v) => {
                    match self.try_send_step(v) {
                        SendStep.Sent() => { return true; }
                        SendStep.Closed(_) => { return false; }
                        SendStep.Full(back) => {
                            pending = Option.Some(back);
                            yield_now();
                        }
                    }
                }
                Option.None() => { return false; }
            }
        }
    }

    // Attempts to dequeue an item without suspending.
    pub fn try_recv(self^) -> Option<T> {
        match self.try_recv_step() {
            RecvStep.Item(v) => { return Option.Some(v); }
            RecvStep.Empty() => { return Option.None(); }
            RecvStep.Closed() => { return Option.None(); }
        }
    }

    // Receives the next item, suspending while empty and open.
    // Returns `Option.None` when the channel is closed and empty.
    pub fn recv(self^) -> Option<T> {
        loop {
            match self.try_recv_step() {
                RecvStep.Item(v) => { return Option.Some(v); }
                RecvStep.Closed() => { return Option.None(); }
                RecvStep.Empty() => { yield_now(); }
            }
        }
    }

    // Closes the channel; pending receivers drain remaining buffered items then observe `None`.
    pub fn close(self^) {
        self.spin_lock();
        unsafe {
            let p: ChanState<T>^& = self.state.^&;
            let st: ChanState<T>~& = p.cast_mut();
            st.*.closed = true;
        }
        self.spin_unlock();
    }

    pub fn is_closed(self^) -> bool {
        self.spin_lock();
        let res = self.state.closed;
        self.spin_unlock();
        return res;
    }

    pub fn len(self^) -> i64 {
        self.spin_lock();
        let n = self.state.inbox.len() + self.state.outbox.len();
        self.spin_unlock();
        return n;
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
            yield_now();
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
        yield_now();
    }
}

// Non-generic RAII release token for `task.Mutex<T>`.
struct AsyncLockRelease<@m> {
    locked: AtomicI32^m;
}

impl<@m> Drop for AsyncLockRelease<@m> {
    fn drop(self~) {
        atomic_store_ordered(self.locked, 0, MemoryOrder.Release);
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
        loop {
            match self.try_lock() {
                Option.Some(g) => { return g; }
                Option.None() => { yield_now(); }
            }
        }
    }
}
