//! Lazy-initialized reusable bounded blocking thread pool (`blocking(f)`).
//!
//! Spawns a fixed pool of 8 reusable OS worker threads on first `blocking(f)`
//! call. Jobs are queued in an intrusive FIFO list and wake the waiting
//! coroutine via `@__zil_async_wake_addr(&b->done, true)` upon completion.
//!
//! Layout `%__zil_async_blocking = { i32 done, i32 _pad, ptr q_next, ptr env, ptr call_fn, ptr res_ptr, ptr res_drop_fn }`.

use std::fmt::Write as _;

pub(super) fn emit_defs(out: &mut String, linkage: &str, is_windows: bool) {
    let entry_ret_ty = if is_windows { "i32" } else { "ptr" };
    let _ = write!(
        out,
        "\n@__zil_blk_init_state = internal global i32 0\n\
@__zil_blk_mu = internal global [8 x i64] zeroinitializer\n\
@__zil_blk_cv = internal global [8 x i64] zeroinitializer\n\
@__zil_blk_q_head = internal global ptr null\n\
@__zil_blk_q_tail = internal global ptr null\n\
define internal void @__zil_async_blk_ensure() {{\n\
entry:\n\
  %s0 = load atomic i32, ptr @__zil_blk_init_state acquire, align 4\n\
  %ready = icmp eq i32 %s0, 2\n\
  br i1 %ready, label %done, label %try_init\n\
try_init:\n\
  %cas = cmpxchg ptr @__zil_blk_init_state, i32 0, i32 1 acq_rel acquire\n\
  %won = extractvalue {{ i32, i1 }} %cas, 1\n\
  br i1 %won, label %do_init, label %wait_init\n\
do_init:\n\
  call void @__zil_os_mu_init(ptr @__zil_blk_mu)\n\
  call void @__zil_os_cv_init(ptr @__zil_blk_cv)\n\
  br label %spawn_loop\n\
spawn_loop:\n\
  %i = phi i32 [ 0, %do_init ], [ %inext, %spawn_body ]\n\
  %more = icmp slt i32 %i, 8\n\
  br i1 %more, label %spawn_body, label %init_done\n\
spawn_body:\n\
  %__ok = call i1 @__zil_os_spawn_detached(ptr @__zil_async_blocking_worker, ptr null)\n\
  %inext = add i32 %i, 1\n\
  br label %spawn_loop\n\
init_done:\n\
  store atomic i32 2, ptr @__zil_blk_init_state release, align 4\n\
  ret void\n\
wait_init:\n\
  %sw = load atomic i32, ptr @__zil_blk_init_state acquire, align 4\n\
  %ok = icmp eq i32 %sw, 2\n\
  br i1 %ok, label %done, label %wait_init\n\
done:\n\
  ret void\n\
}}\n\
define internal {entry_ret_ty} @__zil_async_blocking_worker(ptr %_arg) {{\n\
entry:\n\
  br label %outer\n\
outer:\n\
  call void @__zil_os_mu_lock(ptr @__zil_blk_mu)\n\
  br label %wait_loop\n\
wait_loop:\n\
  %hd = load ptr, ptr @__zil_blk_q_head\n\
  %empty = icmp eq ptr %hd, null\n\
  br i1 %empty, label %sleep, label %pop\n\
sleep:\n\
  call void @__zil_os_cv_wait(ptr @__zil_blk_cv, ptr @__zil_blk_mu)\n\
  br label %wait_loop\n\
pop:\n\
  %nx_p = getelementptr inbounds %__zil_async_blocking, ptr %hd, i32 0, i32 2\n\
  %nx = load ptr, ptr %nx_p\n\
  store ptr null, ptr %nx_p\n\
  store ptr %nx, ptr @__zil_blk_q_head\n\
  %now_empty = icmp eq ptr %nx, null\n\
  br i1 %now_empty, label %clear_tail, label %run_job\n\
clear_tail:\n\
  store ptr null, ptr @__zil_blk_q_tail\n\
  br label %run_job\n\
run_job:\n\
  call void @__zil_os_mu_unlock(ptr @__zil_blk_mu)\n\
  %dn_p = getelementptr inbounds %__zil_async_blocking, ptr %hd, i32 0, i32 0\n\
  %ev_p = getelementptr inbounds %__zil_async_blocking, ptr %hd, i32 0, i32 3\n\
  %cf_p = getelementptr inbounds %__zil_async_blocking, ptr %hd, i32 0, i32 4\n\
  %rp_p = getelementptr inbounds %__zil_async_blocking, ptr %hd, i32 0, i32 5\n\
  %env = load ptr, ptr %ev_p\n\
  %cfn = load ptr, ptr %cf_p\n\
  %res = load ptr, ptr %rp_p\n\
  call void %cfn(ptr %env, ptr %res)\n\
  %has_env = icmp ne ptr %env, null\n\
  br i1 %has_env, label %free_env, label %mark_done\n\
free_env:\n\
  call void @free(ptr %env)\n\
  store ptr null, ptr %ev_p\n\
  br label %mark_done\n\
mark_done:\n\
  store atomic i32 1, ptr %dn_p release, align 4\n\
  call void @__zil_async_wake_addr(ptr %dn_p, i1 true)\n\
  br label %outer\n\
}}\n\
define {linkage}ptr @__zil_async_blocking_spawn(ptr %env, ptr %call_fn, ptr %res_ptr, ptr %res_drop_fn) {{\n\
entry:\n\
  %sz_p = getelementptr %__zil_async_blocking, ptr null, i32 1\n\
  %sz = ptrtoint ptr %sz_p to i64\n\
  %b = call ptr @calloc(i64 1, i64 %sz)\n\
  %oom = icmp eq ptr %b, null\n\
  br i1 %oom, label %fail, label %init\n\
fail:\n\
  call void @abort()\n\
  unreachable\n\
init:\n\
  %ev_p = getelementptr inbounds %__zil_async_blocking, ptr %b, i32 0, i32 3\n\
  store ptr %env, ptr %ev_p\n\
  %cf_p = getelementptr inbounds %__zil_async_blocking, ptr %b, i32 0, i32 4\n\
  store ptr %call_fn, ptr %cf_p\n\
  %rp_p = getelementptr inbounds %__zil_async_blocking, ptr %b, i32 0, i32 5\n\
  store ptr %res_ptr, ptr %rp_p\n\
  %rd_p = getelementptr inbounds %__zil_async_blocking, ptr %b, i32 0, i32 6\n\
  store ptr %res_drop_fn, ptr %rd_p\n\
  call void @__zil_async_blk_ensure()\n\
  call void @__zil_os_mu_lock(ptr @__zil_blk_mu)\n\
  %nx_p = getelementptr inbounds %__zil_async_blocking, ptr %b, i32 0, i32 2\n\
  store ptr null, ptr %nx_p\n\
  %tail = load ptr, ptr @__zil_blk_q_tail\n\
  %empty = icmp eq ptr %tail, null\n\
  br i1 %empty, label %push_empty, label %push_tail\n\
push_empty:\n\
  store ptr %b, ptr @__zil_blk_q_head\n\
  store ptr %b, ptr @__zil_blk_q_tail\n\
  br label %notify\n\
push_tail:\n\
  %tnx = getelementptr inbounds %__zil_async_blocking, ptr %tail, i32 0, i32 2\n\
  store ptr %b, ptr %tnx\n\
  store ptr %b, ptr @__zil_blk_q_tail\n\
  br label %notify\n\
notify:\n\
  call void @__zil_os_cv_signal(ptr @__zil_blk_cv)\n\
  call void @__zil_os_mu_unlock(ptr @__zil_blk_mu)\n\
  ret ptr %b\n\
}}\n\
define {linkage}i1 @__zil_async_blocking_poll(ptr %b, ptr %node) {{\n\
entry:\n\
  %dn_p = getelementptr inbounds %__zil_async_blocking, ptr %b, i32 0, i32 0\n\
  %pk = call i32 @__zil_async_park_i32(ptr %node, ptr %dn_p, i32 0, ptr null)\n\
  %is_done = icmp eq i32 %pk, 0\n\
  ret i1 %is_done\n\
}}\n\
define {linkage}void @__zil_async_blocking_finish(ptr %b, i1 %cancelled) {{\n\
entry:\n\
  %rp_p = getelementptr inbounds %__zil_async_blocking, ptr %b, i32 0, i32 5\n\
  %rp = load ptr, ptr %rp_p\n\
  br i1 %cancelled, label %check_drop, label %free_res\n\
check_drop:\n\
  %rd_p = getelementptr inbounds %__zil_async_blocking, ptr %b, i32 0, i32 6\n\
  %rd = load ptr, ptr %rd_p\n\
  %has_rd = icmp ne ptr %rd, null\n\
  br i1 %has_rd, label %do_drop, label %free_res\n\
do_drop:\n\
  call void %rd(ptr %rp)\n\
  br label %free_res\n\
free_res:\n\
  %has_rp = icmp ne ptr %rp, null\n\
  br i1 %has_rp, label %do_free_rp, label %free_b\n\
do_free_rp:\n\
  call void @free(ptr %rp)\n\
  br label %free_b\n\
free_b:\n\
  call void @free(ptr %b)\n\
  ret void\n\
}}\n"
    );
}
