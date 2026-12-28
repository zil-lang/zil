//! Modular wake-driven M:N fixed-thread-pool coroutine executor runtime
//! (`spec/async.md §4–§10`).
//!
//! Emitted only when `CodegenReachability::uses_stackless_async` is true so
//! non-async programs pay zero code-size or runtime overhead (`§10.2`), and
//! bounded-group helpers (`group.rs`) are emitted only when
//! `CodegenReachability::uses_bounded_async` is true.
//!
//! Submodules:
//! - `os`: cross-platform mutex, monotonic condvar, monotonic clock, CPU count, detached thread
//! - `waker`: `%__zil_waker` atomic state machine (`IDLE`/`RUNNING`/`NOTIFIED`/`DONE`), TLS waker, `block_on`
//! - `pool`: lazy M:N fixed worker thread pool & intrusive FIFO ready queue
//! - `park`: 64-shard wait table with zero-allocation per-frame `%__zil_wait_node`
//! - `timer`: binary min-heap timer queue integrated with worker timed condvar sleep
//! - `task`: structured `%__zil_async_scope` & `%__zil_async_task` spawn/step/cancel/quiescence
//! - `blocking`: lazy reusable bounded blocking OS thread pool
//! - `group`: optional bounded `TaskGroup` & one-shot reservation helpers
//! - `io_reactor`: optional event-driven async I/O reactor (`epoll` / `WSAPoll`)

mod blocking;
mod group;
mod io_reactor;
mod os;
mod park;
mod pool;
mod serial;
mod task;
mod timer;
mod waker;

#[cfg(test)]
mod lifecycle_model;

/// Emits cross-CGU `declare` prototypes for the stackless async runtime helpers.
pub(super) fn emit_stackless_async_runtime_decls(
    out: &mut String,
    uses_bounded_async: bool,
    uses_async_io: bool,
) {
    out.push_str("declare ptr @__zil_async_frame_alloc(i64)\n");
    out.push_str("declare void @__zil_async_frame_free(ptr, i64)\n");
    out.push_str("declare i32 @__zil_async_block_on(ptr, ptr, ptr)\n");
    out.push_str("declare void @__zil_async_yield_cur()\n");
    out.push_str("declare void @__zil_async_node_disarm(ptr)\n");
    out.push_str("declare i32 @__zil_async_park_i32(ptr, ptr, i32, ptr)\n");
    out.push_str("declare i32 @__zil_async_park_i64(ptr, ptr, i64, ptr)\n");
    out.push_str("declare void @__zil_async_wake_addr(ptr, i1)\n");
    out.push_str("declare i32 @__zil_async_sleep_arm(ptr, i64, ptr)\n");
    out.push_str("declare i32 @__zil_async_sleep_poll(ptr, i64, ptr)\n");
    out.push_str("declare ptr @__zil_async_scope_new()\n");
    out.push_str("declare ptr @__zil_async_scope_alloc(ptr, i64)\n");
    out.push_str("declare ptr @__zil_async_scope_alloc_task(ptr, i64)\n");
    out.push_str("declare void @__zil_async_scope_drop(ptr)\n");
    out.push_str("declare ptr @__zil_async_task_spawn(ptr, ptr, i32, ptr, ptr, ptr, ptr, ptr)\n");
    out.push_str("declare i32 @__zil_async_task_step_single(ptr)\n");
    out.push_str("declare i1 @__zil_async_task_is_ready(ptr)\n");
    out.push_str("declare i32 @__zil_async_task_step(ptr, ptr)\n");
    out.push_str("declare i32 @__zil_async_task_scope_epoch(ptr)\n");
    out.push_str("declare i32 @__zil_async_task_wait_scope(ptr, i32, ptr, ptr)\n");
    out.push_str("declare void @__zil_async_task_cancel_req(ptr)\n");
    out.push_str("declare void @__zil_async_task_drop_handle(ptr)\n");
    out.push_str("declare void @__zil_async_task_finish_wait(ptr)\n");
    out.push_str("declare void @__zil_async_task_drop_result(ptr)\n");
    out.push_str("declare void @__zil_async_scope_cancel_all(ptr)\n");
    out.push_str("declare i1 @__zil_async_scope_has_unfinished(ptr)\n");
    out.push_str("declare i1 @__zil_async_scope_poll_drain(ptr, ptr)\n");
    out.push_str("declare ptr @__zil_async_blocking_spawn(ptr, ptr, ptr, ptr)\n");
    out.push_str("declare i1 @__zil_async_blocking_poll(ptr, ptr)\n");
    out.push_str("declare void @__zil_async_blocking_finish(ptr, i1)\n");
    serial::emit_decls(out);
    if uses_bounded_async {
        group::emit_decls(out);
    }
    if uses_async_io {
        io_reactor::emit_decls(out);
    }
}

/// Emits all LLVM 23 IR definitions for the wake-driven M:N host executor
/// (or static BSS pools when `no_heap` is `Some(...)`).
pub(super) fn emit_stackless_async_runtime_defs(
    out: &mut String,
    linkage: &str,
    is_windows: bool,
    uses_bounded_async: bool,
    uses_async_io: bool,
    no_heap: Option<zil_base::NoHeapAsyncStoragePlan>,
) {
    os::emit_defs(out, is_windows);
    waker::emit_defs(out, linkage, no_heap.is_some());
    park::emit_defs(out, linkage, uses_async_io);
    timer::emit_defs(out, linkage, no_heap.is_some());
    pool::emit_defs(out, is_windows, uses_async_io);
    serial::emit_defs(out, linkage, no_heap.is_some());
    task::emit_defs(out, linkage, uses_bounded_async, no_heap);
    if no_heap.is_none() {
        blocking::emit_defs(out, linkage, is_windows);
    }
    if uses_bounded_async {
        group::emit_defs(out, linkage, no_heap);
    }
    if uses_async_io {
        io_reactor::emit_defs(out, linkage, is_windows);
    }
}
