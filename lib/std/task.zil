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
    cap: i64;
    head: i64;
    tail: i64;
    count: i64;
    closed: bool;
    recv_waiters: i64;
    send_waiters: i64;
    recv_notified: bool;
    send_notified: bool;
}

enum SendFast<T> {
    Sent,
    Slow(T),
    Closed(T),
}

enum RecvFast<T> {
    Item(T),
    Slow,
    Closed,
}

// Bounded MPMC channel (`spec/async.md §9`).
// Backed by a compact `Vec<Option<T>>` ring buffer protected by a 3-state
// user-space async-adaptive lock (`0` unlocked, `1` locked, `2` locked with
// parked async waiters) backed by `async_wait_i32`/`async_wake_i32`.
// Under uncontended or single-core bursts the fast path stays entirely in one
// L1 cache line; under multi-core MPMC contention contending tasks cooperatively
// park in user space (~40ns, zero OS thread blocking) instead of generating
// cross-core CAS RFO storms.
// Direct `recv()` never removes an item before a suspension point, so losing
// arms in `select` never steal messages (`spec/async.md §7.6`).
pub struct Chan<T> {
    lock: AtomicI32;
    recv_epoch: AtomicI32;
    send_epoch: AtomicI32;
    state: ChanState<T>;
}

impl<T> Chan<T> {
    pub fn new(capacity: i64) -> Chan<T> {
        let cap = if capacity > 0i64 { capacity } else { 1i64 };
        var buf: Vec<Option<T>> = Vec.new();
        let _ = buf.reserve(cap);
        var i: i64 = 0i64;
        while i < cap {
            buf.push(Option.None());
            i += 1i64;
        }
        return Chan {
            lock: AtomicI32.new(0),
            recv_epoch: AtomicI32.new(0),
            send_epoch: AtomicI32.new(0),
            state: ChanState {
                buf: buf,
                cap: cap,
                head: 0i64,
                tail: 0i64,
                count: 0i64,
                closed: false,
                recv_waiters: 0i64,
                send_waiters: 0i64,
                recv_notified: false,
                send_notified: false,
            },
        };
    }

    fn try_lock_fast(self^) -> bool {
        let (_, ok) = atomic_compare_exchange_ordered(
            self.lock^,
            0,
            1,
            MemoryOrder.Acquire,
            MemoryOrder.Relaxed,
        );
        return ok;
    }

    // Synchronous lock for non-suspending methods (`try_send`, `try_recv`, `close`,
    // `is_closed`, `len`, and cancel-cleanup `defer`). Critical sections are ~15ns
    // and never suspend; contended retry sets state `2` so parked async lock
    // waiters are always woken on unlock.
    fn lock_sync(self^) {
        if self.try_lock_fast() {
            return;
        }
        loop {
            while atomic_load_ordered(self.lock^, MemoryOrder.Relaxed) != 0 {}
            let (_, ok) = atomic_compare_exchange_ordered(
                self.lock^,
                0,
                2,
                MemoryOrder.Acquire,
                MemoryOrder.Relaxed,
            );
            if ok {
                return;
            }
        }
    }

    // Cooperative async lock for contended `send`/`recv` paths.
    // Parks contending coroutines on `self.lock == 2` so the active core bursts
    // in L1 cache without cross-core RFO storms; cancel-safe `defer` passes the
    // wake baton if cancelled before acquiring.
    fn lock_async(self^) {
        var waiting_lock: bool = true;
        defer {
            if waiting_lock {
                async_wake_i32(self.lock^, false);
            }
        }
        loop {
            let cur = atomic_load_ordered(self.lock^, MemoryOrder.Relaxed);
            if cur == 0 {
                let (_, ok) = atomic_compare_exchange_ordered(
                    self.lock^,
                    0,
                    2,
                    MemoryOrder.Acquire,
                    MemoryOrder.Relaxed,
                );
                if ok {
                    waiting_lock = false;
                    return;
                }
            } else {
                if cur == 1 {
                    let _ = atomic_compare_exchange_ordered(
                        self.lock^,
                        1,
                        2,
                        MemoryOrder.Relaxed,
                        MemoryOrder.Relaxed,
                    );
                }
                async_wait_i32(self.lock^, 2);
            }
        }
    }

    fn unlock(self^) {
        let (_, ok) = atomic_compare_exchange_ordered(
            self.lock^,
            1,
            0,
            MemoryOrder.Release,
            MemoryOrder.Relaxed,
        );
        if !ok {
            atomic_store_ordered(self.lock^, 0, MemoryOrder.Release);
            async_wake_i32(self.lock^, false);
        }
    }

    fn try_send_fast(self^, val: T) -> SendFast<T> {
        if !self.try_lock_fast() {
            return SendFast.Slow(val);
        }
        var wake_recv: bool = false;
        unsafe {
            let p: ChanState<T>^& = self.state.^&;
            let st: ChanState<T>~& = p.cast_mut();
            if st.*.closed {
                self.unlock();
                return SendFast.Closed(val);
            }
            if st.*.count >= st.*.cap {
                self.unlock();
                return SendFast.Slow(val);
            }
            let tail = st.*.tail;
            let _ = replace(st.*.buf.at_mut(tail).*, Option.Some(val));
            let next_tail = tail + 1i64;
            st.*.tail = if next_tail == st.*.cap { 0i64 } else { next_tail };
            st.*.count += 1i64;
            if st.*.recv_waiters > 0i64 && !st.*.recv_notified {
                st.*.recv_notified = true;
                wake_recv = true;
                let _ = atomic_fetch_add_ordered(self.recv_epoch^, 1, MemoryOrder.Release);
            }
        }
        self.unlock();
        if wake_recv {
            async_wake_i32(self.recv_epoch^, false);
        }
        return SendFast.Sent();
    }

    fn try_recv_fast(self^) -> RecvFast<T> {
        if !self.try_lock_fast() {
            return RecvFast.Slow();
        }
        var out: Option<T> = Option.None();
        var wake_send: bool = false;
        unsafe {
            let p: ChanState<T>^& = self.state.^&;
            let st: ChanState<T>~& = p.cast_mut();
            if st.*.count == 0i64 {
                let is_closed = st.*.closed;
                self.unlock();
                if is_closed {
                    return RecvFast.Closed();
                }
                return RecvFast.Slow();
            }
            let head = st.*.head;
            out = replace(st.*.buf.at_mut(head).*, Option.None());
            let next_head = head + 1i64;
            st.*.head = if next_head == st.*.cap { 0i64 } else { next_head };
            st.*.count -= 1i64;
            if st.*.send_waiters > 0i64 && !st.*.send_notified {
                st.*.send_notified = true;
                wake_send = true;
                let _ = atomic_fetch_add_ordered(self.send_epoch^, 1, MemoryOrder.Release);
            }
        }
        self.unlock();
        if wake_send {
            async_wake_i32(self.send_epoch^, false);
        }
        match out {
            Option.Some(v) => { return RecvFast.Item(v); }
            Option.None() => { return RecvFast.Closed(); }
        }
    }

    fn send_slow(self^, val: T) -> bool {
        var pending: Option<T> = Option.Some(val);
        var waiting: bool = false;
        defer {
            if waiting {
                self.lock_sync();
                unsafe {
                    let p: ChanState<T>^& = self.state.^&;
                    let st: ChanState<T>~& = p.cast_mut();
                    st.*.send_notified = false;
                    if st.*.send_waiters > 0i64 {
                        st.*.send_waiters -= 1i64;
                    }
                }
                let _ = atomic_fetch_add_ordered(self.send_epoch^, 1, MemoryOrder.Release);
                self.unlock();
                async_wake_i32(self.send_epoch^, false);
            }
        }
        loop {
            if !self.try_lock_fast() {
                self.lock_async();
            }
            var done_ok: bool = false;
            var done_closed: bool = false;
            var wake_recv: bool = false;
            var wake_send: bool = false;
            var ep: i32 = 0;
            unsafe {
                let p: ChanState<T>^& = self.state.^&;
                let st: ChanState<T>~& = p.cast_mut();
                if st.*.closed {
                    if waiting {
                        st.*.send_notified = false;
                        if st.*.send_waiters > 0i64 {
                            st.*.send_waiters -= 1i64;
                        }
                        waiting = false;
                    }
                    done_closed = true;
                } else if st.*.count < st.*.cap {
                    var cur: Option<T> = Option.None();
                    swap(pending, cur);
                    match cur {
                        Option.Some(v) => {
                            let tail = st.*.tail;
                            let _ = replace(st.*.buf.at_mut(tail).*, Option.Some(v));
                            let next_tail = tail + 1i64;
                            st.*.tail = if next_tail == st.*.cap { 0i64 } else { next_tail };
                            st.*.count += 1i64;
                            if waiting {
                                st.*.send_notified = false;
                                if st.*.send_waiters > 0i64 {
                                    st.*.send_waiters -= 1i64;
                                }
                                waiting = false;
                            }
                            if st.*.recv_waiters > 0i64 && !st.*.recv_notified {
                                st.*.recv_notified = true;
                                wake_recv = true;
                                let _ = atomic_fetch_add_ordered(self.recv_epoch^, 1, MemoryOrder.Release);
                            }
                            if st.*.send_waiters > 0i64 && !st.*.send_notified && st.*.count < st.*.cap {
                                st.*.send_notified = true;
                                wake_send = true;
                                let _ = atomic_fetch_add_ordered(self.send_epoch^, 1, MemoryOrder.Release);
                            }
                            done_ok = true;
                        }
                        Option.None() => {
                            if waiting {
                                st.*.send_notified = false;
                                if st.*.send_waiters > 0i64 {
                                    st.*.send_waiters -= 1i64;
                                }
                                waiting = false;
                            }
                            done_closed = true;
                        }
                    }
                } else {
                    if !waiting {
                        st.*.send_waiters += 1i64;
                        waiting = true;
                    } else {
                        st.*.send_notified = false;
                    }
                    ep = atomic_load_ordered(self.send_epoch^, MemoryOrder.Relaxed);
                }
            }
            self.unlock();
            if wake_recv {
                async_wake_i32(self.recv_epoch^, false);
            }
            if wake_send {
                async_wake_i32(self.send_epoch^, false);
            }
            if done_ok {
                return true;
            }
            if done_closed {
                return false;
            }
            async_wait_i32(self.send_epoch^, ep);
        }
    }

    fn recv_slow(self^) -> Option<T> {
        var waiting: bool = false;
        defer {
            if waiting {
                self.lock_sync();
                unsafe {
                    let p: ChanState<T>^& = self.state.^&;
                    let st: ChanState<T>~& = p.cast_mut();
                    st.*.recv_notified = false;
                    if st.*.recv_waiters > 0i64 {
                        st.*.recv_waiters -= 1i64;
                    }
                }
                let _ = atomic_fetch_add_ordered(self.recv_epoch^, 1, MemoryOrder.Release);
                self.unlock();
                async_wake_i32(self.recv_epoch^, false);
            }
        }
        loop {
            if !self.try_lock_fast() {
                self.lock_async();
            }
            var out: Option<T> = Option.None();
            var got_item: bool = false;
            var done_closed: bool = false;
            var wake_send: bool = false;
            var wake_recv: bool = false;
            var ep: i32 = 0;
            unsafe {
                let p: ChanState<T>^& = self.state.^&;
                let st: ChanState<T>~& = p.cast_mut();
                if st.*.count > 0i64 {
                    let head = st.*.head;
                    out = replace(st.*.buf.at_mut(head).*, Option.None());
                    let next_head = head + 1i64;
                    st.*.head = if next_head == st.*.cap { 0i64 } else { next_head };
                    st.*.count -= 1i64;
                    if waiting {
                        st.*.recv_notified = false;
                        if st.*.recv_waiters > 0i64 {
                            st.*.recv_waiters -= 1i64;
                        }
                        waiting = false;
                    }
                    if st.*.send_waiters > 0i64 && !st.*.send_notified {
                        st.*.send_notified = true;
                        wake_send = true;
                        let _ = atomic_fetch_add_ordered(self.send_epoch^, 1, MemoryOrder.Release);
                    }
                    if st.*.recv_waiters > 0i64 && !st.*.recv_notified && st.*.count > 0i64 {
                        st.*.recv_notified = true;
                        wake_recv = true;
                        let _ = atomic_fetch_add_ordered(self.recv_epoch^, 1, MemoryOrder.Release);
                    }
                    got_item = true;
                } else if st.*.closed {
                    if waiting {
                        st.*.recv_notified = false;
                        if st.*.recv_waiters > 0i64 {
                            st.*.recv_waiters -= 1i64;
                        }
                        waiting = false;
                    }
                    done_closed = true;
                } else {
                    if !waiting {
                        st.*.recv_waiters += 1i64;
                        waiting = true;
                    } else {
                        st.*.recv_notified = false;
                    }
                    ep = atomic_load_ordered(self.recv_epoch^, MemoryOrder.Relaxed);
                }
            }
            self.unlock();
            if wake_send {
                async_wake_i32(self.send_epoch^, false);
            }
            if wake_recv {
                async_wake_i32(self.recv_epoch^, false);
            }
            if got_item {
                return out;
            }
            if done_closed {
                return Option.None();
            }
            async_wait_i32(self.recv_epoch^, ep);
        }
    }

    // Attempts to enqueue `val` without suspending.
    // Returns `Option.None` on success, or `Option.Some(val)` if full or closed.
    pub fn try_send(self^, val: T) -> Option<T> {
        self.lock_sync();
        var wake_recv: bool = false;
        unsafe {
            let p: ChanState<T>^& = self.state.^&;
            let st: ChanState<T>~& = p.cast_mut();
            if st.*.closed || st.*.count >= st.*.cap {
                self.unlock();
                return Option.Some(val);
            }
            let tail = st.*.tail;
            let _ = replace(st.*.buf.at_mut(tail).*, Option.Some(val));
            let next_tail = tail + 1i64;
            st.*.tail = if next_tail == st.*.cap { 0i64 } else { next_tail };
            st.*.count += 1i64;
            if st.*.recv_waiters > 0i64 && !st.*.recv_notified {
                st.*.recv_notified = true;
                wake_recv = true;
                let _ = atomic_fetch_add_ordered(self.recv_epoch^, 1, MemoryOrder.Release);
            }
        }
        self.unlock();
        if wake_recv {
            async_wake_i32(self.recv_epoch^, false);
        }
        return Option.None();
    }

    // Sends `val`, parking while the buffer is full.
    // Returns `true` if delivered, `false` if the channel is closed.
    pub fn send(self^, val: T) -> bool {
        match self.try_send_fast(val) {
            SendFast.Sent() => { return true; }
            SendFast.Closed(_) => { return false; }
            SendFast.Slow(back) => { return self.send_slow(back); }
        }
    }

    // Attempts to dequeue an item without suspending.
    pub fn try_recv(self^) -> Option<T> {
        self.lock_sync();
        var out: Option<T> = Option.None();
        var wake_send: bool = false;
        unsafe {
            let p: ChanState<T>^& = self.state.^&;
            let st: ChanState<T>~& = p.cast_mut();
            if st.*.count == 0i64 {
                self.unlock();
                return Option.None();
            }
            let head = st.*.head;
            out = replace(st.*.buf.at_mut(head).*, Option.None());
            let next_head = head + 1i64;
            st.*.head = if next_head == st.*.cap { 0i64 } else { next_head };
            st.*.count -= 1i64;
            if st.*.send_waiters > 0i64 && !st.*.send_notified {
                st.*.send_notified = true;
                wake_send = true;
                let _ = atomic_fetch_add_ordered(self.send_epoch^, 1, MemoryOrder.Release);
            }
        }
        self.unlock();
        if wake_send {
            async_wake_i32(self.send_epoch^, false);
        }
        return out;
    }

    // Receives the next item, parking while empty and open.
    // Returns `Option.None` when the channel is closed and empty.
    pub fn recv(self^) -> Option<T> {
        match self.try_recv_fast() {
            RecvFast.Item(v) => { return Option.Some(v); }
            RecvFast.Closed() => { return Option.None(); }
            RecvFast.Slow() => { return self.recv_slow(); }
        }
    }

    // Closes the channel; pending receivers drain remaining buffered items then observe `None`.
    pub fn close(self^) {
        self.lock_sync();
        unsafe {
            let p: ChanState<T>^& = self.state.^&;
            let st: ChanState<T>~& = p.cast_mut();
            st.*.closed = true;
        }
        let _ = atomic_fetch_add_ordered(self.recv_epoch^, 1, MemoryOrder.Release);
        let _ = atomic_fetch_add_ordered(self.send_epoch^, 1, MemoryOrder.Release);
        self.unlock();
        async_wake_i32(self.recv_epoch^, true);
        async_wake_i32(self.send_epoch^, true);
    }

    pub fn is_closed(self^) -> bool {
        self.lock_sync();
        let res = self.state.closed;
        self.unlock();
        return res;
    }

    pub fn len(self^) -> i64 {
        self.lock_sync();
        let n = self.state.count;
        self.unlock();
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
