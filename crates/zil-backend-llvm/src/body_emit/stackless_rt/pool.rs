//! Lazy-initialized M:N fixed worker thread pool with batched ready-queue
//! popping, per-worker LIFO `runnext` fast slot, and sleeping-guarded condvar
//! wakeups.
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
@__zil_exec_q_len = internal global i64 0\n\
@__zil_exec_sleeping = internal global i32 0\n\
@__zil_tls_is_worker = internal thread_local global i32 0\n\
@__zil_tls_runnext = internal thread_local global ptr null\n\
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
  %is_w = load i32, ptr @__zil_tls_is_worker\n\
  %on_worker = icmp ne i32 %is_w, 0\n\
  br i1 %on_worker, label %try_lifo, label %push_global\n\
try_lifo:\n\
  %rn = load ptr, ptr @__zil_tls_runnext\n\
  %rn_empty = icmp eq ptr %rn, null\n\
  br i1 %rn_empty, label %chk_no_sleep, label %push_global\n\
chk_no_sleep:\n\
  %slp0 = load atomic i32, ptr @__zil_exec_sleeping acquire, align 4\n\
  %none_slp = icmp eq i32 %slp0, 0\n\
  br i1 %none_slp, label %stash_lifo, label %push_global\n\
stash_lifo:\n\
  store ptr %w, ptr @__zil_tls_runnext\n\
  ret void\n\
push_global:\n\
  call void @__zil_async_pool_enqueue_global(ptr %w)\n\
  ret void\n\
}}\n\
define internal void @__zil_async_pool_enqueue_global(ptr %w) {{\n\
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
  br label %inc_len\n\
push_nonempty:\n\
  %t_nx_p = getelementptr inbounds %__zil_waker, ptr %tail, i32 0, i32 4\n\
  store ptr %w, ptr %t_nx_p\n\
  store ptr %w, ptr @__zil_exec_q_tail\n\
  br label %inc_len\n\
inc_len:\n\
  %ql = load i64, ptr @__zil_exec_q_len\n\
  %ql1 = add i64 %ql, 1\n\
  store i64 %ql1, ptr @__zil_exec_q_len\n\
  %slp = load atomic i32, ptr @__zil_exec_sleeping acquire, align 4\n\
  %has_slp = icmp sgt i32 %slp, 0\n\
  br i1 %has_slp, label %do_sig, label %unlock_done\n\
do_sig:\n\
  call void @__zil_os_cv_signal(ptr @__zil_exec_cv)\n\
  br label %unlock_done\n\
unlock_done:\n\
  call void @__zil_os_mu_unlock(ptr @__zil_exec_mu)\n\
  ret void\n\
}}\n\
define internal {entry_ret_ty} @__zil_async_pool_worker(ptr %_arg) {{\n\
entry:\n\
  store i32 1, ptr @__zil_tls_is_worker\n\
  %exp_buf = alloca [32 x ptr]\n\
  %batch = alloca [16 x ptr]\n\
  %b_idx = alloca i32\n\
  %b_cnt = alloca i32\n\
  %lifo = alloca i32\n\
  store i32 0, ptr %b_idx\n\
  store i32 0, ptr %b_cnt\n\
  store i32 0, ptr %lifo\n\
  br label %next_work\n\
next_work:\n\
  %bi = load i32, ptr %b_idx\n\
  %bc = load i32, ptr %b_cnt\n\
  %has_b = icmp slt i32 %bi, %bc\n\
  br i1 %has_b, label %take_batch, label %chk_lifo\n\
take_batch:\n\
  %bi1 = add i32 %bi, 1\n\
  store i32 %bi1, ptr %b_idx\n\
  %bi64 = sext i32 %bi to i64\n\
  %bslot = getelementptr inbounds [16 x ptr], ptr %batch, i64 0, i64 %bi64\n\
  %bw = load ptr, ptr %bslot\n\
  br label %run_waker\n\
chk_lifo:\n\
  %rn = load ptr, ptr @__zil_tls_runnext\n\
  %has_rn = icmp ne ptr %rn, null\n\
  %lc = load i32, ptr %lifo\n\
  %lc_ok = icmp slt i32 %lc, 32\n\
  %take_rn = and i1 %has_rn, %lc_ok\n\
  br i1 %take_rn, label %use_lifo, label %outer\n\
use_lifo:\n\
  store ptr null, ptr @__zil_tls_runnext\n\
  %lc1 = add i32 %lc, 1\n\
  store i32 %lc1, ptr %lifo\n\
  br label %run_waker\n\
outer:\n\
  store i32 0, ptr %lifo\n\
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
  br i1 %fmore, label %fire_step, label %next_work\n\
fire_step:\n\
  %fi64 = sext i32 %fi to i64\n\
  %wp = getelementptr inbounds [32 x ptr], ptr %exp_buf, i64 0, i64 %fi64\n\
  %ew = load ptr, ptr %wp\n\
  call void @__zil_async_waker_wake(ptr %ew)\n\
  %fi_next = add i32 %fi, 1\n\
  br label %fire_loop\n\
check_q:\n\
  %hd0 = load ptr, ptr @__zil_exec_q_head\n\
  %q_empty = icmp eq ptr %hd0, null\n\
  br i1 %q_empty, label %check_rn_before_sleep, label %pop_batch_init\n\
check_rn_before_sleep:\n\
  %rn_s = load ptr, ptr @__zil_tls_runnext\n\
  %has_rn_s = icmp ne ptr %rn_s, null\n\
  br i1 %has_rn_s, label %run_deferred_rn, label %wait_sleep\n\
run_deferred_rn:\n\
  call void @__zil_os_mu_unlock(ptr @__zil_exec_mu)\n\
  store ptr null, ptr @__zil_tls_runnext\n\
  br label %run_waker\n\
wait_sleep:\n\
  %__s_inc = atomicrmw add ptr @__zil_exec_sleeping, i32 1 release, align 4\n\
  %t_len = load i64, ptr @__zil_timer_len\n\
  %has_t = icmp sgt i64 %t_len, 0\n\
  br i1 %has_t, label %wait_timed, label %wait_forever\n\
wait_timed:\n\
  %t_data = load ptr, ptr @__zil_timer_data\n\
  %t0 = load ptr, ptr %t_data\n\
  %dl_p = getelementptr inbounds %__zil_wait_node, ptr %t0, i32 0, i32 9\n\
  %dl = load i64, ptr %dl_p\n\
  call void @__zil_os_cv_timedwait_ns(ptr @__zil_exec_cv, ptr @__zil_exec_mu, i64 %dl)\n\
  br label %wake_from_sleep\n\
wait_forever:\n\
  call void @__zil_os_cv_wait(ptr @__zil_exec_cv, ptr @__zil_exec_mu)\n\
  br label %wake_from_sleep\n\
wake_from_sleep:\n\
  %__s_dec = atomicrmw sub ptr @__zil_exec_sleeping, i32 1 release, align 4\n\
  br label %acquire_work\n\
pop_batch_init:\n\
  %ql0 = load i64, ptr @__zil_exec_q_len\n\
  %qplus = add i64 %ql0, 3\n\
  %qdiv = lshr i64 %qplus, 2\n\
  %gt16 = icmp ugt i64 %qdiv, 16\n\
  %want64 = select i1 %gt16, i64 16, i64 %qdiv\n\
  %is0 = icmp eq i64 %want64, 0\n\
  %want_clamped = select i1 %is0, i64 1, i64 %want64\n\
  %want = trunc i64 %want_clamped to i32\n\
  br label %pop_loop\n\
pop_loop:\n\
  %pcur = phi ptr [ %hd0, %pop_batch_init ], [ %pnx, %pop_step ]\n\
  %pcnt = phi i32 [ 0, %pop_batch_init ], [ %pcnt1, %pop_step ]\n\
  %p_has = icmp ne ptr %pcur, null\n\
  %p_more = icmp slt i32 %pcnt, %want\n\
  %p_go = and i1 %p_has, %p_more\n\
  br i1 %p_go, label %pop_step, label %pop_done\n\
pop_step:\n\
  %pnx_p = getelementptr inbounds %__zil_waker, ptr %pcur, i32 0, i32 4\n\
  %pnx = load ptr, ptr %pnx_p\n\
  store ptr null, ptr %pnx_p\n\
  %pc64 = sext i32 %pcnt to i64\n\
  %pslot = getelementptr inbounds [16 x ptr], ptr %batch, i64 0, i64 %pc64\n\
  store ptr %pcur, ptr %pslot\n\
  %pcnt1 = add i32 %pcnt, 1\n\
  br label %pop_loop\n\
pop_done:\n\
  store ptr %pcur, ptr @__zil_exec_q_head\n\
  %now_empty = icmp eq ptr %pcur, null\n\
  br i1 %now_empty, label %clear_tail, label %sub_len\n\
clear_tail:\n\
  store ptr null, ptr @__zil_exec_q_tail\n\
  store i64 0, ptr @__zil_exec_q_len\n\
  br label %unlock_batch\n\
sub_len:\n\
  %pcnt64 = sext i32 %pcnt to i64\n\
  %rem_ok = icmp uge i64 %ql0, %pcnt64\n\
  %qrem = sub i64 %ql0, %pcnt64\n\
  %qnew = select i1 %rem_ok, i64 %qrem, i64 0\n\
  store i64 %qnew, ptr @__zil_exec_q_len\n\
  br label %unlock_batch\n\
unlock_batch:\n\
  call void @__zil_os_mu_unlock(ptr @__zil_exec_mu)\n\
  store i32 1, ptr %b_idx\n\
  store i32 %pcnt, ptr %b_cnt\n\
  %first_slot = getelementptr inbounds [16 x ptr], ptr %batch, i64 0, i64 0\n\
  %first_w = load ptr, ptr %first_slot\n\
  br label %run_waker\n\
run_waker:\n\
  %hd = phi ptr [ %bw, %take_batch ], [ %rn, %use_lifo ], [ %rn_s, %run_deferred_rn ], [ %first_w, %unlock_batch ]\n\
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
  br i1 %parked, label %next_work, label %requeue\n\
requeue:\n\
  call void @__zil_async_pool_enqueue_global(ptr %hd)\n\
  br label %next_work\n\
after_done:\n\
  call void @__zil_async_task_finish(ptr %task, i32 %pst)\n\
  br label %next_work\n\
}}\n"
    );
}
