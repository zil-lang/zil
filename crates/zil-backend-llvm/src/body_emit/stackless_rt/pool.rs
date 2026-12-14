//! Lazy-initialized M:N fixed worker thread pool and intrusive FIFO ready queue.
//!
//! Spawns `clamp(cpu_count, 2, 16)` reusable OS worker threads on first async
//! task or timer use. Workers integrate timer min-heap expiration into their
//! `cv_timedwait` / `cv_wait` sleep loop so idle workers consume 0% CPU and
//! wake on exact timer deadlines or ready-queue pushes.

use std::fmt::Write as _;

pub(super) fn emit_defs(out: &mut String, is_windows: bool) {
    let entry_ret_ty = if is_windows { "i32" } else { "ptr" };
    let _ = write!(
        out,
        "\n@__zil_exec_init_state = internal global i32 0\n\
@__zil_exec_mu = internal global [8 x i64] zeroinitializer\n\
@__zil_exec_cv = internal global [8 x i64] zeroinitializer\n\
@__zil_exec_q_head = internal global ptr null\n\
@__zil_exec_q_tail = internal global ptr null\n\
define internal void @__zil_async_exec_ensure() {{\n\
entry:\n\
  %s0 = load atomic i32, ptr @__zil_exec_init_state acquire, align 4\n\
  %ready = icmp eq i32 %s0, 2\n\
  br i1 %ready, label %done, label %try_init\n\
try_init:\n\
  %cas = cmpxchg ptr @__zil_exec_init_state, i32 0, i32 1 acq_rel acquire\n\
  %won = extractvalue {{ i32, i1 }} %cas, 1\n\
  br i1 %won, label %do_init, label %wait_init\n\
do_init:\n\
  call void @__zil_os_mu_init(ptr @__zil_exec_mu)\n\
  call void @__zil_os_cv_init(ptr @__zil_exec_cv)\n\
  %nw = call i32 @__zil_os_worker_count()\n\
  br label %spawn_loop\n\
spawn_loop:\n\
  %i = phi i32 [ 0, %do_init ], [ %i_next, %spawn_body ]\n\
  %more = icmp slt i32 %i, %nw\n\
  br i1 %more, label %spawn_body, label %init_done\n\
spawn_body:\n\
  %__ok = call i1 @__zil_os_spawn_detached(ptr @__zil_async_pool_worker, ptr null)\n\
  %i_next = add i32 %i, 1\n\
  br label %spawn_loop\n\
init_done:\n\
  store atomic i32 2, ptr @__zil_exec_init_state release, align 4\n\
  ret void\n\
wait_init:\n\
  %sw = load atomic i32, ptr @__zil_exec_init_state acquire, align 4\n\
  %w_ready = icmp eq i32 %sw, 2\n\
  br i1 %w_ready, label %done, label %wait_init\n\
done:\n\
  ret void\n\
}}\n\
define internal void @__zil_async_pool_enqueue(ptr %w) {{\n\
entry:\n\
  call void @__zil_async_exec_ensure()\n\
  call void @__zil_os_mu_lock(ptr @__zil_exec_mu)\n\
  %nx_p = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 4\n\
  store ptr null, ptr %nx_p\n\
  %tail = load ptr, ptr @__zil_exec_q_tail\n\
  %is_empty = icmp eq ptr %tail, null\n\
  br i1 %is_empty, label %push_empty, label %push_nonempty\n\
push_empty:\n\
  store ptr %w, ptr @__zil_exec_q_head\n\
  store ptr %w, ptr @__zil_exec_q_tail\n\
  br label %notify\n\
push_nonempty:\n\
  %t_nx_p = getelementptr inbounds %__zil_waker, ptr %tail, i32 0, i32 4\n\
  store ptr %w, ptr %t_nx_p\n\
  store ptr %w, ptr @__zil_exec_q_tail\n\
  br label %notify\n\
notify:\n\
  call void @__zil_os_cv_signal(ptr @__zil_exec_cv)\n\
  call void @__zil_os_mu_unlock(ptr @__zil_exec_mu)\n\
  ret void\n\
}}\n\
define internal {entry_ret_ty} @__zil_async_pool_worker(ptr %_arg) {{\n\
entry:\n\
  %exp_buf = alloca [32 x ptr]\n\
  br label %outer\n\
outer:\n\
  call void @__zil_os_mu_lock(ptr @__zil_exec_mu)\n\
  br label %acquire_work\n\
acquire_work:\n\
  %n_exp = call i32 @__zil_async_timer_pop_expired_locked(ptr %exp_buf, i32 32)\n\
  %has_exp = icmp sgt i32 %n_exp, 0\n\
  br i1 %has_exp, label %fire_timers, label %check_q\n\
fire_timers:\n\
  call void @__zil_os_mu_unlock(ptr @__zil_exec_mu)\n\
  br label %fire_loop\n\
fire_loop:\n\
  %fi = phi i32 [ 0, %fire_timers ], [ %fi_next, %fire_step ]\n\
  %fmore = icmp slt i32 %fi, %n_exp\n\
  br i1 %fmore, label %fire_step, label %outer\n\
fire_step:\n\
  %fi64 = sext i32 %fi to i64\n\
  %wp = getelementptr inbounds [32 x ptr], ptr %exp_buf, i64 0, i64 %fi64\n\
  %ew = load ptr, ptr %wp\n\
  call void @__zil_async_waker_wake(ptr %ew)\n\
  %fi_next = add i32 %fi, 1\n\
  br label %fire_loop\n\
check_q:\n\
  %hd = load ptr, ptr @__zil_exec_q_head\n\
  %q_empty = icmp eq ptr %hd, null\n\
  br i1 %q_empty, label %wait_sleep, label %pop_task\n\
wait_sleep:\n\
  %t_len = load i64, ptr @__zil_timer_len\n\
  %has_t = icmp sgt i64 %t_len, 0\n\
  br i1 %has_t, label %wait_timed, label %wait_forever\n\
wait_timed:\n\
  %t_data = load ptr, ptr @__zil_timer_data\n\
  %t0 = load ptr, ptr %t_data\n\
  %dl_p = getelementptr inbounds %__zil_wait_node, ptr %t0, i32 0, i32 9\n\
  %dl = load i64, ptr %dl_p\n\
  call void @__zil_os_cv_timedwait_ns(ptr @__zil_exec_cv, ptr @__zil_exec_mu, i64 %dl)\n\
  br label %acquire_work\n\
wait_forever:\n\
  call void @__zil_os_cv_wait(ptr @__zil_exec_cv, ptr @__zil_exec_mu)\n\
  br label %acquire_work\n\
pop_task:\n\
  %nx_p = getelementptr inbounds %__zil_waker, ptr %hd, i32 0, i32 4\n\
  %nx = load ptr, ptr %nx_p\n\
  store ptr null, ptr %nx_p\n\
  store ptr %nx, ptr @__zil_exec_q_head\n\
  %now_empty = icmp eq ptr %nx, null\n\
  br i1 %now_empty, label %clear_tail, label %unlock_and_run\n\
clear_tail:\n\
  store ptr null, ptr @__zil_exec_q_tail\n\
  br label %unlock_and_run\n\
unlock_and_run:\n\
  call void @__zil_os_mu_unlock(ptr @__zil_exec_mu)\n\
  %wst_p = getelementptr inbounds %__zil_waker, ptr %hd, i32 0, i32 0\n\
  %__wprev = atomicrmw xchg ptr %wst_p, i32 1 seq_cst, align 4\n\
  %tp = getelementptr inbounds %__zil_waker, ptr %hd, i32 0, i32 2\n\
  %task = load ptr, ptr %tp\n\
  %cf_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 1\n\
  %fr_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 8\n\
  %pf_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 9\n\
  %rp_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 11\n\
  %frame = load ptr, ptr %fr_p\n\
  %poll_fn = load ptr, ptr %pf_p\n\
  %res_ptr = load ptr, ptr %rp_p\n\
  store ptr %hd, ptr @__zil_tls_cur_waker\n\
  %pst = call i32 %poll_fn(ptr %frame, ptr %res_ptr, ptr %cf_p)\n\
  store ptr null, ptr @__zil_tls_cur_waker\n\
  %is_pend = icmp eq i32 %pst, 1\n\
  br i1 %is_pend, label %after_pend, label %after_done\n\
after_pend:\n\
  %pcas = cmpxchg ptr %wst_p, i32 1, i32 0 acq_rel acquire\n\
  %parked = extractvalue {{ i32, i1 }} %pcas, 1\n\
  br i1 %parked, label %outer, label %requeue\n\
requeue:\n\
  call void @__zil_async_pool_enqueue(ptr %hd)\n\
  br label %outer\n\
after_done:\n\
  call void @__zil_async_task_finish(ptr %task, i32 %pst)\n\
  br label %outer\n\
}}\n"
    );
}
