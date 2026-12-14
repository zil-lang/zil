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

struct ChanState<T> {
    buf: Vec<Option<T>>;
    head: i64;
    count: i64;
    cap: i64;
    recv_waiters: i64;
    send_waiters: i64;
    recv_notified: bool;
    send_notified: bool;
    closed: bool;
}

enum SendStep<T> {
    Sent,
    Full(T, i32),
    Closed(T),
}

enum RecvStep<T> {
    Item(T),
    Empty(i32),
    Closed,
}

// Bounded MPMC channel (`spec/async.md §9`).
// Full `send` parks until space opens; `recv` parks until an item arrives or
// the channel closes. Direct `recv()` never removes an item before a suspension
// point, so losing arms in `select` never steal messages (`spec/async.md §7.6`).
pub struct Chan<T> {
    locked: AtomicI32;
    recv_epoch: AtomicI32;
    send_epoch: AtomicI32;
    state: ChanState<T>;
}

impl<T> Chan<T> {
    pub fn new(capacity: i64) -> Chan<T> {
        let cap = if capacity > 0i64 { capacity } else { 1i64 };
        return Chan {
            locked: AtomicI32.new(0),
            recv_epoch: AtomicI32.new(0),
            send_epoch: AtomicI32.new(0),
            state: ChanState {
                buf: Vec.new(),
                head: 0i64,
                count: 0i64,
                cap: cap,
                recv_waiters: 0i64,
                send_waiters: 0i64,
                recv_notified: false,
                send_notified: false,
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
            while atomic_load_ordered(self.locked^, MemoryOrder.Relaxed) != 0 {
            }
        }
    }

    fn spin_unlock(self^) {
        atomic_store_ordered(self.locked^, 0, MemoryOrder.Release);
    }

    fn grow_ring_locked(st: ChanState<T>~&) {
        unsafe {
            let old_len = st.*.buf.len();
            var new_len: i64 = 1i64;
            if old_len == 0i64 {
                if st.*.cap <= 256i64 {
                    new_len = st.*.cap;
                } else {
                    new_len = 64i64;
                }
            } else {
                let doubled = old_len * 2i64;
                if doubled > st.*.cap {
                    new_len = st.*.cap;
                } else {
                    new_len = doubled;
                }
            }
            if new_len < 1i64 {
                new_len = 1i64;
            }
            var nbuf: Vec<Option<T>> = Vec.new();
            let _ = nbuf.reserve(new_len);
            let cnt = st.*.count;
            var idx = st.*.head;
            var i: i64 = 0i64;
            while i < cnt {
                let slot = st.*.buf.at_mut(idx);
                let elem = replace(slot.*, Option.None());
                nbuf.push(elem);
                idx += 1i64;
                if idx >= old_len {
                    idx = 0i64;
                }
                i += 1i64;
            }
            while i < new_len {
                nbuf.push(Option.None());
                i += 1i64;
            }
            st.*.buf = nbuf;
            st.*.head = 0i64;
        }
    }

    fn try_send_step(self^, val: T, was_waiting: bool, register_waiter: bool) -> SendStep<T> {
        self.spin_lock();
        var wake_recv: bool = false;
        var wake_more_send: bool = false;
        unsafe {
            let p: ChanState<T>^& = self.state.^&;
            let st: ChanState<T>~& = p.cast_mut();
            if was_waiting {
                st.*.send_notified = false;
                if st.*.send_waiters > 0i64 {
                    st.*.send_waiters -= 1i64;
                }
            }
            if st.*.closed {
                self.spin_unlock();
                return SendStep.Closed(val);
            }
            if st.*.count >= st.*.cap {
                let ep = atomic_load_ordered(self.send_epoch^, MemoryOrder.Relaxed);
                if register_waiter {
                    st.*.send_waiters += 1i64;
                }
                self.spin_unlock();
                return SendStep.Full(val, ep);
            }
            if st.*.count == st.*.buf.len() {
                Chan.grow_ring_locked(st);
            }
            let blen = st.*.buf.len();
            var tail = st.*.head + st.*.count;
            if tail >= blen {
                tail -= blen;
            }
            let slot = st.*.buf.at_mut(tail);
            let _ = replace(slot.*, Option.Some(val));
            st.*.count += 1i64;
            if st.*.recv_waiters > 0i64 && !st.*.recv_notified {
                st.*.recv_notified = true;
                wake_recv = true;
                let _ = atomic_fetch_add_ordered(self.recv_epoch^, 1, MemoryOrder.Release);
            }
            if was_waiting && st.*.count < st.*.cap && st.*.send_waiters > 0i64 && !st.*.send_notified {
                st.*.send_notified = true;
                wake_more_send = true;
                let _ = atomic_fetch_add_ordered(self.send_epoch^, 1, MemoryOrder.Release);
            }
        }
        self.spin_unlock();
        if wake_recv {
            async_wake_i32(self.recv_epoch^, false);
        }
        if wake_more_send {
            async_wake_i32(self.send_epoch^, false);
        }
        return SendStep.Sent();
    }

    fn try_recv_step(self^, was_waiting: bool, register_waiter: bool) -> RecvStep<T> {
        self.spin_lock();
        var wake_send: bool = false;
        var wake_more_recv: bool = false;
        unsafe {
            let p: ChanState<T>^& = self.state.^&;
            let st: ChanState<T>~& = p.cast_mut();
            if was_waiting {
                st.*.recv_notified = false;
                if st.*.recv_waiters > 0i64 {
                    st.*.recv_waiters -= 1i64;
                }
            }
            if st.*.count > 0i64 {
                let blen = st.*.buf.len();
                let hd = st.*.head;
                let slot = st.*.buf.at_mut(hd);
                let out = replace(slot.*, Option.None());
                var next_hd = hd + 1i64;
                if next_hd >= blen {
                    next_hd = 0i64;
                }
                st.*.head = next_hd;
                st.*.count -= 1i64;
                if st.*.send_waiters > 0i64 && !st.*.send_notified {
                    st.*.send_notified = true;
                    wake_send = true;
                    let _ = atomic_fetch_add_ordered(self.send_epoch^, 1, MemoryOrder.Release);
                }
                if was_waiting && st.*.count > 0i64 && st.*.recv_waiters > 0i64 && !st.*.recv_notified {
                    st.*.recv_notified = true;
                    wake_more_recv = true;
                    let _ = atomic_fetch_add_ordered(self.recv_epoch^, 1, MemoryOrder.Release);
                }
                self.spin_unlock();
                if wake_send {
                    async_wake_i32(self.send_epoch^, false);
                }
                if wake_more_recv {
                    async_wake_i32(self.recv_epoch^, false);
                }
                match out {
                    Option.Some(v) => { return RecvStep.Item(v); }
                    Option.None() => { return RecvStep.Closed(); }
                }
            }
            let is_closed = st.*.closed;
            if is_closed {
                self.spin_unlock();
                return RecvStep.Closed();
            }
            let ep = atomic_load_ordered(self.recv_epoch^, MemoryOrder.Relaxed);
            if register_waiter {
                st.*.recv_waiters += 1i64;
            }
            self.spin_unlock();
            return RecvStep.Empty(ep);
        }
    }

    // Attempts to enqueue `val` without suspending.
    // Returns `Option.None` on success, or `Option.Some(val)` if full or closed.
    pub fn try_send(self^, val: T) -> Option<T> {
        match self.try_send_step(val, false, false) {
            SendStep.Sent() => { return Option.None(); }
            SendStep.Full(v, _) => { return Option.Some(v); }
            SendStep.Closed(v) => { return Option.Some(v); }
        }
    }

    // Sends `val`, parking while the buffer is full.
    // Returns `true` if delivered, `false` if the channel is closed.
    pub fn send(self^, val: T) -> bool {
        var waiting: bool = false;
        defer {
            if waiting {
                self.spin_lock();
                unsafe {
                    let p: ChanState<T>^& = self.state.^&;
                    let st: ChanState<T>~& = p.cast_mut();
                    st.*.send_notified = false;
                    if st.*.send_waiters > 0i64 {
                        st.*.send_waiters -= 1i64;
                    }
                }
                let _ = atomic_fetch_add_ordered(self.send_epoch^, 1, MemoryOrder.Release);
                self.spin_unlock();
                async_wake_i32(self.send_epoch^, false);
            }
        }
        var pending: Option<T> = Option.Some(val);
        loop {
            var cur: Option<T> = Option.None();
            swap(pending, cur);
            match cur {
                Option.Some(v) => {
                    match self.try_send_step(v, waiting, true) {
                        SendStep.Sent() => {
                            waiting = false;
                            return true;
                        }
                        SendStep.Closed(_) => {
                            waiting = false;
                            return false;
                        }
                        SendStep.Full(back, ep) => {
                            waiting = true;
                            pending = Option.Some(back);
                            async_wait_i32(self.send_epoch^, ep);
                        }
                    }
                }
                Option.None() => {
                    waiting = false;
                    return false;
                }
            }
        }
    }

    // Attempts to dequeue an item without suspending.
    pub fn try_recv(self^) -> Option<T> {
        match self.try_recv_step(false, false) {
            RecvStep.Item(v) => { return Option.Some(v); }
            RecvStep.Empty(_) => { return Option.None(); }
            RecvStep.Closed() => { return Option.None(); }
        }
    }

    // Receives the next item, parking while empty and open.
    // Returns `Option.None` when the channel is closed and empty.
    pub fn recv(self^) -> Option<T> {
        var waiting: bool = false;
        defer {
            if waiting {
                self.spin_lock();
                unsafe {
                    let p: ChanState<T>^& = self.state.^&;
                    let st: ChanState<T>~& = p.cast_mut();
                    st.*.recv_notified = false;
                    if st.*.recv_waiters > 0i64 {
                        st.*.recv_waiters -= 1i64;
                    }
                }
                let _ = atomic_fetch_add_ordered(self.recv_epoch^, 1, MemoryOrder.Release);
                self.spin_unlock();
                async_wake_i32(self.recv_epoch^, false);
            }
        }
        loop {
            match self.try_recv_step(waiting, true) {
                RecvStep.Item(v) => {
                    waiting = false;
                    return Option.Some(v);
                }
                RecvStep.Closed() => {
                    waiting = false;
                    return Option.None();
                }
                RecvStep.Empty(ep) => {
                    waiting = true;
                    async_wait_i32(self.recv_epoch^, ep);
                }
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
        let _ = atomic_fetch_add_ordered(self.recv_epoch^, 1, MemoryOrder.Release);
        let _ = atomic_fetch_add_ordered(self.send_epoch^, 1, MemoryOrder.Release);
        self.spin_unlock();
        async_wake_i32(self.recv_epoch^, true);
        async_wake_i32(self.send_epoch^, true);
    }

    pub fn is_closed(self^) -> bool {
        self.spin_lock();
        let res = self.state.closed;
        self.spin_unlock();
        return res;
    }

    pub fn len(self^) -> i64 {
        self.spin_lock();
        let n = self.state.count;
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
