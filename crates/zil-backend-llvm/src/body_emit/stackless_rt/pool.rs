//! Lock-free M:N work-stealing fixed worker thread pool (`spec/async.md §4–§10`).
//!
//! Architecture (Tokio-style bounded ring + lock-free batch injector):
//! - Up to 16 workers (`clamp(cpu_count, 2, 16)`), each owning a 256-slot
//!   lock-free bounded work-stealing ring buffer (`%__zil_worker_q`) with a
//!   packed `(steal: u32 << 32) | (real: u32)` head and monotonic `tail`, plus
//!   a thread-local LIFO `runnext` fast slot (capped at 32 consecutive steals
//!   for fairness).
//! - External threads (`main` spawning tasks) and `park.rs` batch wakes push
//!   onto a wait-free Vyukov intrusive MPSC FIFO (`@__zil_exec_inj_tail` /
//!   `@__zil_exec_inj_head` + `@__zil_exec_inj_stub`), preserving FIFO fairness
//!   with zero spinlock contention on enqueue and bounded non-blocking batch
//!   dequeue under `@__zil_exec_inj_pop_lock`.
//! - `@__zil_exec_mu` / `@__zil_exec_cv` are touched ONLY when workers
//!   actually sleep or are woken from sleep, guarded by Dekker `seq_cst`
//!   checks on `@__zil_exec_sleeping` to guarantee zero lost wakeups.

use std::fmt::Write as _;

pub(super) fn emit_defs(out: &mut String, is_windows: bool, uses_async_io: bool) {
    let entry_ret_ty = if is_windows { "i32" } else { "ptr" };
    let linux_io_driver = uses_async_io && !is_windows;
    let cv_slp_global = if linux_io_driver {
        "@__zil_exec_cv_sleeping = internal global i32 0\n"
    } else {
        ""
    };
    let wake_io_prefix = if linux_io_driver {
        "  %dp = load atomic i32, ptr @__zil_io_driver_parked seq_cst, align 4\n\
  %has_dp = icmp ne i32 %dp, 0\n\
  br i1 %has_dp, label %wake_evfd, label %chk_cv_slp\n\
wake_evfd:\n\
  call void @__zil_io_wake_eventfd()\n\
  br i1 %broadcast, label %chk_cv_slp, label %ret_early\n\
chk_cv_slp:\n\
  %cvs = load atomic i32, ptr @__zil_exec_cv_sleeping seq_cst, align 4\n\
  %has_cvs = icmp sgt i32 %cvs, 0\n\
  br i1 %has_cvs, label %lock_cv, label %ret_early\n\
ret_early:\n\
  ret void\n\
lock_cv:\n"
    } else {
        ""
    };
    let io_alloca = if linux_io_driver {
        "  %io_out = alloca ptr\n"
    } else {
        ""
    };
    let periodic_io_ir = if linux_io_driver {
        "  %p_io_did = call i1 @__zil_io_poll_once(i32 %wid, i32 0, i32 0, ptr %io_out)\n\
  %p_io_w = load ptr, ptr %io_out\n\
  %p_io_ok = icmp ne ptr %p_io_w, null\n\
  br i1 %p_io_ok, label %run_waker, label %periodic_inj\n"
    } else {
        "  br label %periodic_inj\n"
    };
    let periodic_io_phi = if linux_io_driver {
        ", [ %p_io_w, %periodic_io ], [ %s_io_w, %io_park_got ]"
    } else {
        ""
    };
    let search_fail_io_ir = if linux_io_driver {
        "  %s_dl = call i64 @__zil_async_timer_earliest_ns()\n\
  %s_no_t = icmp eq i64 %s_dl, 9223372036854775807\n\
  br i1 %s_no_t, label %io_park_inf, label %io_park_timed\n\
io_park_inf:\n\
  br label %io_park_call\n\
io_park_timed:\n\
  %s_now = call i64 @__zil_os_now_ns()\n\
  %s_due = icmp ule i64 %s_dl, %s_now\n\
  br i1 %s_due, label %next_work, label %io_calc_ms\n\
io_calc_ms:\n\
  %s_diff = sub i64 %s_dl, %s_now\n\
  %s_r = add i64 %s_diff, 999999\n\
  %s_ms64 = udiv i64 %s_r, 1000000\n\
  %s_gt = icmp ugt i64 %s_ms64, 60000\n\
  %s_cl = select i1 %s_gt, i64 60000, i64 %s_ms64\n\
  %s_lt1 = icmp ult i64 %s_cl, 1\n\
  %s_cl2 = select i1 %s_lt1, i64 1, i64 %s_cl\n\
  %s_ms32 = trunc i64 %s_cl2 to i32\n\
  br label %io_park_call\n\
io_park_call:\n\
  %io_tms = phi i32 [ -1, %io_park_inf ], [ %s_ms32, %io_calc_ms ]\n\
  %did_io = call i1 @__zil_io_poll_once(i32 %wid, i32 %nw, i32 %io_tms, ptr %io_out)\n\
  br i1 %did_io, label %io_park_got, label %cv_sleep_enter\n\
io_park_got:\n\
  %s_io_w = load ptr, ptr %io_out\n\
  %s_io_ok = icmp ne ptr %s_io_w, null\n\
  br i1 %s_io_ok, label %run_waker, label %next_work\n\
cv_sleep_enter:\n"
    } else {
        ""
    };
    let cv_slp_inc = if linux_io_driver {
        "  %__cvs_inc = atomicrmw add ptr @__zil_exec_cv_sleeping, i32 1 seq_cst, align 4\n"
    } else {
        ""
    };
    let cv_slp_dec_a = if linux_io_driver {
        "  %__cvs_a = atomicrmw sub ptr @__zil_exec_cv_sleeping, i32 1 seq_cst, align 4\n"
    } else {
        ""
    };
    let cv_slp_dec_d = if linux_io_driver {
        "  %__cvs_d = atomicrmw sub ptr @__zil_exec_cv_sleeping, i32 1 seq_cst, align 4\n"
    } else {
        ""
    };
    let _ = write!(
        out,
        "\n@__zil_exec_init_state = internal global i32 0\n\
@__zil_exec_nworkers = internal global i32 0\n\
@__zil_exec_mu = internal global [8 x i64] zeroinitializer\n\
@__zil_exec_cv = internal global [8 x i64] zeroinitializer\n\
@__zil_exec_inj_stub = internal global %__zil_waker zeroinitializer, align 64\n\
@__zil_exec_inj_tail = internal global i64 0, align 64\n\
@__zil_exec_inj_head = internal global i64 0, align 64\n\
@__zil_exec_inj_pop_lock = internal global i32 0, align 64\n\
@__zil_exec_sleeping = internal global i32 0, align 64\n\
{cv_slp_global}\
@__zil_exec_searching = internal global i32 0, align 64\n\
@__zil_exec_workers = internal global [16 x %__zil_worker_q] zeroinitializer, align 64\n\
@__zil_tls_worker_id = internal thread_local global i32 -1\n\
@__zil_tls_runnext = internal thread_local global ptr null\n\
@__zil_tls_rng = internal thread_local global i32 246353424\n\
define internal ptr @__zil_inj_pop_one_locked() {{\n\
entry:\n\
  %stub_i = ptrtoint ptr @__zil_exec_inj_stub to i64\n\
  %h0_i = load atomic i64, ptr @__zil_exec_inj_head monotonic, align 8\n\
  %h0 = inttoptr i64 %h0_i to ptr\n\
  %hnx_p0 = getelementptr inbounds %__zil_waker, ptr %h0, i32 0, i32 4\n\
  %n0_i = load atomic i64, ptr %hnx_p0 acquire, align 8\n\
  %is_stub = icmp eq i64 %h0_i, %stub_i\n\
  br i1 %is_stub, label %skip_stub, label %chk_next\n\
skip_stub:\n\
  %n0_null = icmp eq i64 %n0_i, 0\n\
  br i1 %n0_null, label %ret_null, label %adv_stub\n\
adv_stub:\n\
  store atomic i64 %n0_i, ptr @__zil_exec_inj_head release, align 8\n\
  %n0 = inttoptr i64 %n0_i to ptr\n\
  %n0_nx_p = getelementptr inbounds %__zil_waker, ptr %n0, i32 0, i32 4\n\
  %n1_i = load atomic i64, ptr %n0_nx_p acquire, align 8\n\
  br label %chk_next\n\
chk_next:\n\
  %head_i = phi i64 [ %h0_i, %entry ], [ %n0_i, %adv_stub ]\n\
  %head = phi ptr [ %h0, %entry ], [ %n0, %adv_stub ]\n\
  %next_i = phi i64 [ %n0_i, %entry ], [ %n1_i, %adv_stub ]\n\
  %has_next = icmp ne i64 %next_i, 0\n\
  br i1 %has_next, label %pop_fast, label %chk_tail\n\
pop_fast:\n\
  store atomic i64 %next_i, ptr @__zil_exec_inj_head release, align 8\n\
  %h_nx_p = getelementptr inbounds %__zil_waker, ptr %head, i32 0, i32 4\n\
  store atomic i64 0, ptr %h_nx_p monotonic, align 8\n\
  ret ptr %head\n\
chk_tail:\n\
  %tl_i = load atomic i64, ptr @__zil_exec_inj_tail acquire, align 8\n\
  %eq_tl = icmp eq i64 %head_i, %tl_i\n\
  br i1 %eq_tl, label %push_stub, label %ret_null\n\
push_stub:\n\
  %stub_nx_p = getelementptr inbounds %__zil_waker, ptr @__zil_exec_inj_stub, i32 0, i32 4\n\
  store atomic i64 0, ptr %stub_nx_p release, align 8\n\
  %prev_i = atomicrmw xchg ptr @__zil_exec_inj_tail, i64 %stub_i acq_rel, align 8\n\
  %prev = inttoptr i64 %prev_i to ptr\n\
  %prev_nx_p = getelementptr inbounds %__zil_waker, ptr %prev, i32 0, i32 4\n\
  store atomic i64 %stub_i, ptr %prev_nx_p release, align 8\n\
  %h_nx_p2 = getelementptr inbounds %__zil_waker, ptr %head, i32 0, i32 4\n\
  %n2_i = load atomic i64, ptr %h_nx_p2 acquire, align 8\n\
  %has_n2 = icmp ne i64 %n2_i, 0\n\
  br i1 %has_n2, label %pop_after_stub, label %ret_null\n\
pop_after_stub:\n\
  store atomic i64 %n2_i, ptr @__zil_exec_inj_head release, align 8\n\
  store atomic i64 0, ptr %h_nx_p2 monotonic, align 8\n\
  ret ptr %head\n\
ret_null:\n\
  ret ptr null\n\
}}\n\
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
  %stub_init = ptrtoint ptr @__zil_exec_inj_stub to i64\n\
  store atomic i64 %stub_init, ptr @__zil_exec_inj_tail release, align 8\n\
  store atomic i64 %stub_init, ptr @__zil_exec_inj_head release, align 8\n\
  call void @__zil_os_mu_init(ptr @__zil_exec_mu)\n\
  call void @__zil_os_cv_init(ptr @__zil_exec_cv)\n\
  %nw = call i32 @__zil_os_worker_count()\n\
  store atomic i32 %nw, ptr @__zil_exec_nworkers release, align 4\n\
  br label %spawn_loop\n\
spawn_loop:\n\
  %i = phi i32 [ 0, %do_init ], [ %i_next, %spawn_body ]\n\
  %more = icmp slt i32 %i, %nw\n\
  br i1 %more, label %spawn_body, label %init_done\n\
spawn_body:\n\
  %i64 = zext i32 %i to i64\n\
  %arg = inttoptr i64 %i64 to ptr\n\
  %__ok = call i1 @__zil_os_spawn_detached(ptr @__zil_async_pool_worker, ptr %arg)\n\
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
define internal void @__zil_async_pool_wake_sleepers(i1 %broadcast) {{\n\
entry:\n\
{wake_io_prefix}\
  call void @__zil_os_mu_lock(ptr @__zil_exec_mu)\n\
  br i1 %broadcast, label %do_bc, label %do_sig\n\
do_bc:\n\
  call void @__zil_os_cv_broadcast(ptr @__zil_exec_cv)\n\
  br label %unlock\n\
do_sig:\n\
  call void @__zil_os_cv_signal(ptr @__zil_exec_cv)\n\
  br label %unlock\n\
unlock:\n\
  call void @__zil_os_mu_unlock(ptr @__zil_exec_mu)\n\
  ret void\n\
}}\n\
define internal void @__zil_async_pool_enqueue_chain(ptr %first, ptr %last, i32 %count) {{\n\
entry:\n\
  call void @__zil_async_exec_ensure()\n\
  %fi = ptrtoint ptr %first to i64\n\
  %li = ptrtoint ptr %last to i64\n\
  %lnx_p = getelementptr inbounds %__zil_waker, ptr %last, i32 0, i32 4\n\
  store atomic i64 0, ptr %lnx_p release, align 8\n\
  %prev_i = atomicrmw xchg ptr @__zil_exec_inj_tail, i64 %li seq_cst, align 8\n\
  %prev = inttoptr i64 %prev_i to ptr\n\
  %pnx_p = getelementptr inbounds %__zil_waker, ptr %prev, i32 0, i32 4\n\
  store atomic i64 %fi, ptr %pnx_p release, align 8\n\
  %slp = load atomic i32, ptr @__zil_exec_sleeping seq_cst, align 4\n\
  %has_slp = icmp sgt i32 %slp, 0\n\
  br i1 %has_slp, label %chk_multi, label %done\n\
chk_multi:\n\
  %is_multi = icmp sgt i32 %count, 1\n\
  br i1 %is_multi, label %do_wake, label %chk_search\n\
chk_search:\n\
  %srch = load atomic i32, ptr @__zil_exec_searching seq_cst, align 4\n\
  %no_srch = icmp eq i32 %srch, 0\n\
  br i1 %no_srch, label %do_wake, label %done\n\
do_wake:\n\
  call void @__zil_async_pool_wake_sleepers(i1 %is_multi)\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n\
define internal void @__zil_async_pool_dispatch_batch(i32 %wid, ptr %first, ptr %last, i32 %count) {{\n\
entry:\n\
  %w64 = sext i32 %wid to i64\n\
  %mq = getelementptr inbounds [16 x %__zil_worker_q], ptr @__zil_exec_workers, i64 0, i64 %w64\n\
  %mhp = getelementptr inbounds %__zil_worker_q, ptr %mq, i32 0, i32 0\n\
  %mtp = getelementptr inbounds %__zil_worker_q, ptr %mq, i32 0, i32 2\n\
  %mh_pk = load atomic i64, ptr %mhp acquire, align 8\n\
  %m_steal = lshr i64 %mh_pk, 32\n\
  %m_t0 = load i64, ptr %mtp\n\
  %m_diff = sub i64 %m_t0, %m_steal\n\
  %m_used = and i64 %m_diff, 4294967295\n\
  %room_raw = sub i64 256, %m_used\n\
  %cap64 = icmp ugt i64 %room_raw, 64\n\
  %lim0 = select i1 %cap64, i64 64, i64 %room_raw\n\
  %nw0 = load atomic i32, ptr @__zil_exec_nworkers acquire, align 4\n\
  %nw_ok = icmp sgt i32 %nw0, 0\n\
  %nw = select i1 %nw_ok, i32 %nw0, i32 1\n\
  %sh32 = sdiv i32 %count, %nw\n\
  %sh_pos = icmp sgt i32 %sh32, 0\n\
  %sh_cl = select i1 %sh_pos, i32 %sh32, i32 0\n\
  %sh64 = zext i32 %sh_cl to i64\n\
  %use_sh = icmp ult i64 %sh64, %lim0\n\
  %limit = select i1 %use_sh, i64 %sh64, i64 %lim0\n\
  br label %fill_loop\n\
fill_loop:\n\
  %cur = phi ptr [ %first, %entry ], [ %cnx, %fill_step ]\n\
  %cnt = phi i64 [ 0, %entry ], [ %cnt1, %fill_step ]\n\
  %has_c = icmp ne ptr %cur, null\n\
  %under = icmp ult i64 %cnt, %limit\n\
  %go = and i1 %has_c, %under\n\
  br i1 %go, label %fill_step, label %fill_done\n\
fill_step:\n\
  %cnx_p = getelementptr inbounds %__zil_waker, ptr %cur, i32 0, i32 4\n\
  %cnx = load ptr, ptr %cnx_p\n\
  store ptr null, ptr %cnx_p\n\
  %mi_raw = add i64 %m_t0, %cnt\n\
  %mi = and i64 %mi_raw, 255\n\
  %mslot = getelementptr inbounds %__zil_worker_q, ptr %mq, i32 0, i32 4, i64 %mi\n\
  store ptr %cur, ptr %mslot\n\
  %cnt1 = add i64 %cnt, 1\n\
  br label %fill_loop\n\
fill_done:\n\
  %pushed = icmp ugt i64 %cnt, 0\n\
  br i1 %pushed, label %pub_tail, label %chk_rem\n\
pub_tail:\n\
  %m_t1 = add i64 %m_t0, %cnt\n\
  store atomic i64 %m_t1, ptr %mtp seq_cst, align 8\n\
  br label %chk_rem\n\
chk_rem:\n\
  %has_rem = icmp ne ptr %cur, null\n\
  br i1 %has_rem, label %push_rem, label %done\n\
push_rem:\n\
  %cnt32 = trunc i64 %cnt to i32\n\
  %rem_c = sub i32 %count, %cnt32\n\
  %rc_ok = icmp sgt i32 %rem_c, 0\n\
  %rc_final = select i1 %rc_ok, i32 %rem_c, i32 1\n\
  call void @__zil_async_pool_enqueue_chain(ptr %cur, ptr %last, i32 %rc_final)\n\
  ret void\n\
done:\n\
  ret void\n\
}}\n\
define internal void @__zil_ws_push_local(i32 %wid, ptr %w) {{\n\
entry:\n\
  %w64 = sext i32 %wid to i64\n\
  %q = getelementptr inbounds [16 x %__zil_worker_q], ptr @__zil_exec_workers, i64 0, i64 %w64\n\
  %hp = getelementptr inbounds %__zil_worker_q, ptr %q, i32 0, i32 0\n\
  %tp = getelementptr inbounds %__zil_worker_q, ptr %q, i32 0, i32 2\n\
  %h_pk = load atomic i64, ptr %hp acquire, align 8\n\
  %steal = lshr i64 %h_pk, 32\n\
  %t = load i64, ptr %tp\n\
  %diff = sub i64 %t, %steal\n\
  %used = and i64 %diff, 4294967295\n\
  %has_room = icmp ult i64 %used, 256\n\
  br i1 %has_room, label %store_slot, label %overflow\n\
store_slot:\n\
  %idx = and i64 %t, 255\n\
  %slot = getelementptr inbounds %__zil_worker_q, ptr %q, i32 0, i32 4, i64 %idx\n\
  store ptr %w, ptr %slot\n\
  %t1 = add i64 %t, 1\n\
  store atomic i64 %t1, ptr %tp seq_cst, align 8\n\
  %slp = load atomic i32, ptr @__zil_exec_sleeping seq_cst, align 4\n\
  %has_slp = icmp sgt i32 %slp, 0\n\
  br i1 %has_slp, label %chk_srch, label %done\n\
chk_srch:\n\
  %srch = load atomic i32, ptr @__zil_exec_searching acquire, align 4\n\
  %no_srch = icmp eq i32 %srch, 0\n\
  br i1 %no_srch, label %wake_one, label %done\n\
wake_one:\n\
  call void @__zil_async_pool_wake_sleepers(i1 false)\n\
  br label %done\n\
overflow:\n\
  call void @__zil_async_pool_enqueue_chain(ptr %w, ptr %w, i32 1)\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n\
define internal void @__zil_ws_push_local_requeue(i32 %wid, ptr %w) {{\n\
entry:\n\
  %w64 = sext i32 %wid to i64\n\
  %q = getelementptr inbounds [16 x %__zil_worker_q], ptr @__zil_exec_workers, i64 0, i64 %w64\n\
  %hp = getelementptr inbounds %__zil_worker_q, ptr %q, i32 0, i32 0\n\
  %tp = getelementptr inbounds %__zil_worker_q, ptr %q, i32 0, i32 2\n\
  %h_pk = load atomic i64, ptr %hp acquire, align 8\n\
  %steal = lshr i64 %h_pk, 32\n\
  %t = load i64, ptr %tp\n\
  %diff = sub i64 %t, %steal\n\
  %used = and i64 %diff, 4294967295\n\
  %has_room = icmp ult i64 %used, 256\n\
  br i1 %has_room, label %store_slot, label %overflow\n\
store_slot:\n\
  %idx = and i64 %t, 255\n\
  %slot = getelementptr inbounds %__zil_worker_q, ptr %q, i32 0, i32 4, i64 %idx\n\
  store ptr %w, ptr %slot\n\
  %t1 = add i64 %t, 1\n\
  store atomic i64 %t1, ptr %tp seq_cst, align 8\n\
  %has_other_q = icmp ugt i64 %used, 0\n\
  %rn = load ptr, ptr @__zil_tls_runnext\n\
  %has_rn = icmp ne ptr %rn, null\n\
  %has_extra = or i1 %has_other_q, %has_rn\n\
  br i1 %has_extra, label %chk_slp, label %done\n\
chk_slp:\n\
  %slp = load atomic i32, ptr @__zil_exec_sleeping seq_cst, align 4\n\
  %has_slp = icmp sgt i32 %slp, 0\n\
  br i1 %has_slp, label %chk_srch, label %done\n\
chk_srch:\n\
  %srch = load atomic i32, ptr @__zil_exec_searching acquire, align 4\n\
  %no_srch = icmp eq i32 %srch, 0\n\
  br i1 %no_srch, label %wake_one, label %done\n\
wake_one:\n\
  call void @__zil_async_pool_wake_sleepers(i1 false)\n\
  br label %done\n\
overflow:\n\
  call void @__zil_async_pool_enqueue_chain(ptr %w, ptr %w, i32 1)\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n\
define internal ptr @__zil_ws_pop_local(i32 %wid) {{\n\
entry:\n\
  %w64 = sext i32 %wid to i64\n\
  %q = getelementptr inbounds [16 x %__zil_worker_q], ptr @__zil_exec_workers, i64 0, i64 %w64\n\
  %hp = getelementptr inbounds %__zil_worker_q, ptr %q, i32 0, i32 0\n\
  %tp = getelementptr inbounds %__zil_worker_q, ptr %q, i32 0, i32 2\n\
  %t = load i64, ptr %tp\n\
  %t32 = and i64 %t, 4294967295\n\
  br label %loop\n\
loop:\n\
  %h_pk = load atomic i64, ptr %hp acquire, align 8\n\
  %steal = lshr i64 %h_pk, 32\n\
  %real = and i64 %h_pk, 4294967295\n\
  %empty = icmp eq i64 %real, %t32\n\
  br i1 %empty, label %ret_null, label %try_pop\n\
try_pop:\n\
  %idx = and i64 %real, 255\n\
  %slot = getelementptr inbounds %__zil_worker_q, ptr %q, i32 0, i32 4, i64 %idx\n\
  %w = load ptr, ptr %slot\n\
  %r1 = add i64 %real, 1\n\
  %next_real = and i64 %r1, 4294967295\n\
  %no_stealer = icmp eq i64 %steal, %real\n\
  %next_steal = select i1 %no_stealer, i64 %next_real, i64 %steal\n\
  %sh = shl i64 %next_steal, 32\n\
  %next_pk = or i64 %sh, %next_real\n\
  %cas = cmpxchg ptr %hp, i64 %h_pk, i64 %next_pk acq_rel acquire\n\
  %won = extractvalue {{ i64, i1 }} %cas, 1\n\
  br i1 %won, label %ret_w, label %loop\n\
ret_w:\n\
  ret ptr %w\n\
ret_null:\n\
  ret ptr null\n\
}}\n\
define internal ptr @__zil_ws_steal(i32 %me, i32 %victim) {{\n\
entry:\n\
  %m64 = sext i32 %me to i64\n\
  %v64 = sext i32 %victim to i64\n\
  %mq = getelementptr inbounds [16 x %__zil_worker_q], ptr @__zil_exec_workers, i64 0, i64 %m64\n\
  %vq = getelementptr inbounds [16 x %__zil_worker_q], ptr @__zil_exec_workers, i64 0, i64 %v64\n\
  %mhp = getelementptr inbounds %__zil_worker_q, ptr %mq, i32 0, i32 0\n\
  %mtp = getelementptr inbounds %__zil_worker_q, ptr %mq, i32 0, i32 2\n\
  %vhp = getelementptr inbounds %__zil_worker_q, ptr %vq, i32 0, i32 0\n\
  %vtp = getelementptr inbounds %__zil_worker_q, ptr %vq, i32 0, i32 2\n\
  %mh_pk = load atomic i64, ptr %mhp acquire, align 8\n\
  %m_steal = lshr i64 %mh_pk, 32\n\
  %m_t = load i64, ptr %mtp\n\
  %m_used = and i64 %m_t, 4294967295\n\
  %m_diff = sub i64 %m_used, %m_steal\n\
  %m_cnt = and i64 %m_diff, 4294967295\n\
  %m_free_raw = sub i64 256, %m_cnt\n\
  %m_has = icmp sgt i64 %m_free_raw, 0\n\
  %m_free = select i1 %m_has, i64 %m_free_raw, i64 0\n\
  %max_take = add i64 %m_free, 1\n\
  br label %try_loop\n\
try_loop:\n\
  %vh_pk = load atomic i64, ptr %vhp acquire, align 8\n\
  %v_steal = lshr i64 %vh_pk, 32\n\
  %v_real = and i64 %vh_pk, 4294967295\n\
  %busy = icmp ne i64 %v_steal, %v_real\n\
  br i1 %busy, label %ret_null, label %chk_avail\n\
chk_avail:\n\
  %v_t = load atomic i64, ptr %vtp acquire, align 8\n\
  %v_t32 = and i64 %v_t, 4294967295\n\
  %v_diff = sub i64 %v_t32, %v_real\n\
  %avail = and i64 %v_diff, 4294967295\n\
  %is_empty = icmp eq i64 %avail, 0\n\
  br i1 %is_empty, label %ret_null, label %calc_n\n\
calc_n:\n\
  %a1 = add i64 %avail, 1\n\
  %half = lshr i64 %a1, 1\n\
  %c1 = icmp ugt i64 %half, 128\n\
  %n1 = select i1 %c1, i64 128, i64 %half\n\
  %c2 = icmp ugt i64 %n1, %max_take\n\
  %n = select i1 %c2, i64 %max_take, i64 %n1\n\
  %n0 = icmp eq i64 %n, 0\n\
  br i1 %n0, label %ret_null, label %reserve\n\
reserve:\n\
  %rn_sum = add i64 %v_real, %n\n\
  %new_real = and i64 %rn_sum, 4294967295\n\
  %sh_s = shl i64 %v_steal, 32\n\
  %res_pk = or i64 %sh_s, %new_real\n\
  %cas = cmpxchg ptr %vhp, i64 %vh_pk, i64 %res_pk acq_rel acquire\n\
  %won = extractvalue {{ i64, i1 }} %cas, 1\n\
  br i1 %won, label %copy_first, label %try_loop\n\
copy_first:\n\
  %f_idx = and i64 %v_real, 255\n\
  %f_slot = getelementptr inbounds %__zil_worker_q, ptr %vq, i32 0, i32 4, i64 %f_idx\n\
  %first_w = load ptr, ptr %f_slot\n\
  br label %copy_loop\n\
copy_loop:\n\
  %ci = phi i64 [ 1, %copy_first ], [ %ci1, %copy_body ]\n\
  %c_more = icmp ult i64 %ci, %n\n\
  br i1 %c_more, label %copy_body, label %publish_mine\n\
copy_body:\n\
  %vi_raw = add i64 %v_real, %ci\n\
  %vi = and i64 %vi_raw, 255\n\
  %vslot = getelementptr inbounds %__zil_worker_q, ptr %vq, i32 0, i32 4, i64 %vi\n\
  %elem = load ptr, ptr %vslot\n\
  %cim1 = sub i64 %ci, 1\n\
  %mi_raw = add i64 %m_t, %cim1\n\
  %mi = and i64 %mi_raw, 255\n\
  %mslot = getelementptr inbounds %__zil_worker_q, ptr %mq, i32 0, i32 4, i64 %mi\n\
  store ptr %elem, ptr %mslot\n\
  %ci1 = add i64 %ci, 1\n\
  br label %copy_loop\n\
publish_mine:\n\
  %extra = sub i64 %n, 1\n\
  %has_extra = icmp ugt i64 %extra, 0\n\
  br i1 %has_extra, label %upd_mtail, label %release_victim\n\
upd_mtail:\n\
  %mt_new = add i64 %m_t, %extra\n\
  store atomic i64 %mt_new, ptr %mtp release, align 8\n\
  br label %release_victim\n\
release_victim:\n\
  %new_steal_sh = shl i64 %new_real, 32\n\
  br label %rel_loop\n\
rel_loop:\n\
  %cur_vh = load atomic i64, ptr %vhp acquire, align 8\n\
  %cur_vr = and i64 %cur_vh, 4294967295\n\
  %rel_pk = or i64 %new_steal_sh, %cur_vr\n\
  %rcas = cmpxchg ptr %vhp, i64 %cur_vh, i64 %rel_pk acq_rel acquire\n\
  %rwon = extractvalue {{ i64, i1 }} %rcas, 1\n\
  br i1 %rwon, label %ret_first, label %rel_loop\n\
ret_first:\n\
  ret ptr %first_w\n\
ret_null:\n\
  ret ptr null\n\
}}\n\
define internal ptr @__zil_ws_pop_injector(i32 %wid) {{\n\
entry:\n\
  %stub_i = ptrtoint ptr @__zil_exec_inj_stub to i64\n\
  br label %try_loop\n\
try_loop:\n\
  %tries = phi i32 [ 0, %entry ], [ %tries1, %spin_retry ]\n\
  %h0_i = load atomic i64, ptr @__zil_exec_inj_head acquire, align 8\n\
  %h_is_stub = icmp eq i64 %h0_i, %stub_i\n\
  br i1 %h_is_stub, label %chk_stub_nx, label %chk_lock\n\
chk_stub_nx:\n\
  %snx_p0 = getelementptr inbounds %__zil_waker, ptr @__zil_exec_inj_stub, i32 0, i32 4\n\
  %snx0_i = load atomic i64, ptr %snx_p0 acquire, align 8\n\
  %snx_ok = icmp ne i64 %snx0_i, 0\n\
  br i1 %snx_ok, label %chk_lock, label %ret_null\n\
chk_lock:\n\
  %lk = load atomic i32, ptr @__zil_exec_inj_pop_lock monotonic, align 4\n\
  %lk_free = icmp eq i32 %lk, 0\n\
  br i1 %lk_free, label %try_lock, label %spin_retry\n\
try_lock:\n\
  %lcas = cmpxchg ptr @__zil_exec_inj_pop_lock, i32 0, i32 1 acquire monotonic\n\
  %lwon = extractvalue {{ i32, i1 }} %lcas, 1\n\
  br i1 %lwon, label %take_locked, label %spin_retry\n\
spin_retry:\n\
  %tries1 = add i32 %tries, 1\n\
  %more_try = icmp slt i32 %tries1, 16\n\
  br i1 %more_try, label %try_loop, label %ret_null\n\
take_locked:\n\
  %first = call ptr @__zil_inj_pop_one_locked()\n\
  %got0 = icmp eq ptr %first, null\n\
  br i1 %got0, label %unlock_null, label %fill_local_init\n\
unlock_null:\n\
  store atomic i32 0, ptr @__zil_exec_inj_pop_lock release, align 4\n\
  ret ptr null\n\
fill_local_init:\n\
  %w64 = sext i32 %wid to i64\n\
  %mq = getelementptr inbounds [16 x %__zil_worker_q], ptr @__zil_exec_workers, i64 0, i64 %w64\n\
  %mhp = getelementptr inbounds %__zil_worker_q, ptr %mq, i32 0, i32 0\n\
  %mtp = getelementptr inbounds %__zil_worker_q, ptr %mq, i32 0, i32 2\n\
  %mh_pk = load atomic i64, ptr %mhp acquire, align 8\n\
  %m_steal = lshr i64 %mh_pk, 32\n\
  %m_t0 = load i64, ptr %mtp\n\
  %m_diff = sub i64 %m_t0, %m_steal\n\
  %m_used = and i64 %m_diff, 4294967295\n\
  %room_raw = sub i64 256, %m_used\n\
  %cap64 = icmp ugt i64 %room_raw, 64\n\
  %limit = select i1 %cap64, i64 64, i64 %room_raw\n\
  br label %fill_loop\n\
fill_loop:\n\
  %cnt = phi i64 [ 0, %fill_local_init ], [ %cnt1, %fill_store ]\n\
  %under = icmp ult i64 %cnt, %limit\n\
  br i1 %under, label %fill_pop, label %fill_done\n\
fill_pop:\n\
  %cur = call ptr @__zil_inj_pop_one_locked()\n\
  %has_c = icmp ne ptr %cur, null\n\
  br i1 %has_c, label %fill_store, label %fill_done\n\
fill_store:\n\
  %mi_raw = add i64 %m_t0, %cnt\n\
  %mi = and i64 %mi_raw, 255\n\
  %mslot = getelementptr inbounds %__zil_worker_q, ptr %mq, i32 0, i32 4, i64 %mi\n\
  store ptr %cur, ptr %mslot\n\
  %cnt1 = add i64 %cnt, 1\n\
  br label %fill_loop\n\
fill_done:\n\
  store atomic i32 0, ptr @__zil_exec_inj_pop_lock release, align 4\n\
  %pushed = icmp ugt i64 %cnt, 0\n\
  br i1 %pushed, label %pub_tail, label %chk_wake\n\
pub_tail:\n\
  %m_t1 = add i64 %m_t0, %cnt\n\
  store atomic i64 %m_t1, ptr %mtp seq_cst, align 8\n\
  br label %chk_wake\n\
chk_wake:\n\
  %hit_cap = icmp eq i64 %cnt, %limit\n\
  %any_more = or i1 %hit_cap, %pushed\n\
  br i1 %any_more, label %chk_slp, label %ret_first\n\
chk_slp:\n\
  %slp_l = load atomic i32, ptr @__zil_exec_sleeping seq_cst, align 4\n\
  %has_slp_l = icmp sgt i32 %slp_l, 0\n\
  br i1 %has_slp_l, label %do_wake_l, label %ret_first\n\
do_wake_l:\n\
  call void @__zil_async_pool_wake_sleepers(i1 %hit_cap)\n\
  br label %ret_first\n\
ret_first:\n\
  ret ptr %first\n\
ret_null:\n\
  ret ptr null\n\
}}\n\
define internal void @__zil_async_pool_enqueue(ptr %w) {{\n\
entry:\n\
  %wid = load i32, ptr @__zil_tls_worker_id\n\
  %on_w = icmp sge i32 %wid, 0\n\
  br i1 %on_w, label %on_worker, label %push_inj\n\
on_worker:\n\
  %rn = load ptr, ptr @__zil_tls_runnext\n\
  store ptr %w, ptr @__zil_tls_runnext\n\
  %had_rn = icmp ne ptr %rn, null\n\
  br i1 %had_rn, label %demote_old, label %done\n\
demote_old:\n\
  call void @__zil_ws_push_local(i32 %wid, ptr %rn)\n\
  ret void\n\
push_inj:\n\
  call void @__zil_async_pool_enqueue_chain(ptr %w, ptr %w, i32 1)\n\
  ret void\n\
done:\n\
  ret void\n\
}}\n\
define internal void @__zil_async_pool_enqueue_global(ptr %w) {{\n\
entry:\n\
  %wid = load i32, ptr @__zil_tls_worker_id\n\
  %on_w = icmp sge i32 %wid, 0\n\
  br i1 %on_w, label %push_loc, label %push_inj\n\
push_loc:\n\
  call void @__zil_ws_push_local(i32 %wid, ptr %w)\n\
  ret void\n\
push_inj:\n\
  call void @__zil_async_pool_enqueue_chain(ptr %w, ptr %w, i32 1)\n\
  ret void\n\
}}\n\
define internal void @__zil_async_pool_enqueue_requeue(ptr %w) {{\n\
entry:\n\
  %wid = load i32, ptr @__zil_tls_worker_id\n\
  %on_w = icmp sge i32 %wid, 0\n\
  br i1 %on_w, label %push_loc, label %push_inj\n\
push_loc:\n\
  call void @__zil_ws_push_local_requeue(i32 %wid, ptr %w)\n\
  ret void\n\
push_inj:\n\
  call void @__zil_async_pool_enqueue_chain(ptr %w, ptr %w, i32 1)\n\
  ret void\n\
}}\n\
define internal i1 @__zil_ws_any_work_visible(i32 %nw) {{\n\
entry:\n\
  %stub_i = ptrtoint ptr @__zil_exec_inj_stub to i64\n\
  %ih = load atomic i64, ptr @__zil_exec_inj_head seq_cst, align 8\n\
  %ih_ne = icmp ne i64 %ih, %stub_i\n\
  br i1 %ih_ne, label %ret_true, label %chk_inj_tail\n\
chk_inj_tail:\n\
  %it = load atomic i64, ptr @__zil_exec_inj_tail seq_cst, align 8\n\
  %it_ne = icmp ne i64 %it, %stub_i\n\
  br i1 %it_ne, label %ret_true, label %chk_stub_nx\n\
chk_stub_nx:\n\
  %snx_p = getelementptr inbounds %__zil_waker, ptr @__zil_exec_inj_stub, i32 0, i32 4\n\
  %snx = load atomic i64, ptr %snx_p seq_cst, align 8\n\
  %snx_ne = icmp ne i64 %snx, 0\n\
  br i1 %snx_ne, label %ret_true, label %scan_init\n\
scan_init:\n\
  br label %scan_loop\n\
scan_loop:\n\
  %si = phi i32 [ 0, %scan_init ], [ %si1, %scan_next ]\n\
  %more = icmp slt i32 %si, %nw\n\
  br i1 %more, label %scan_check, label %ret_false\n\
scan_check:\n\
  %s64 = sext i32 %si to i64\n\
  %q = getelementptr inbounds [16 x %__zil_worker_q], ptr @__zil_exec_workers, i64 0, i64 %s64\n\
  %hp = getelementptr inbounds %__zil_worker_q, ptr %q, i32 0, i32 0\n\
  %tp = getelementptr inbounds %__zil_worker_q, ptr %q, i32 0, i32 2\n\
  %h_pk = load atomic i64, ptr %hp acquire, align 8\n\
  %real = and i64 %h_pk, 4294967295\n\
  %t = load atomic i64, ptr %tp seq_cst, align 8\n\
  %t32 = and i64 %t, 4294967295\n\
  %non_empty = icmp ne i64 %real, %t32\n\
  br i1 %non_empty, label %ret_true, label %scan_next\n\
scan_next:\n\
  %si1 = add i32 %si, 1\n\
  br label %scan_loop\n\
ret_true:\n\
  ret i1 true\n\
ret_false:\n\
  ret i1 false\n\
}}\n\
define internal {entry_ret_ty} @__zil_async_pool_worker(ptr %wid_arg) {{\n\
entry:\n\
  %wid64 = ptrtoint ptr %wid_arg to i64\n\
  %wid = trunc i64 %wid64 to i32\n\
  store i32 %wid, ptr @__zil_tls_worker_id\n\
  %seed0 = mul i32 %wid, 2654435761\n\
  %seed1 = xor i32 %seed0, 246353424\n\
  %seed_z = icmp eq i32 %seed1, 0\n\
  %seed = select i1 %seed_z, i32 1, i32 %seed1\n\
  store i32 %seed, ptr @__zil_tls_rng\n\
  %exp_buf = alloca [32 x ptr]\n\
{io_alloca}\
  %tick = alloca i32\n\
  %lifo = alloca i32\n\
  store i32 0, ptr %tick\n\
  store i32 0, ptr %lifo\n\
  br label %next_work\n\
next_work:\n\
  %tk0 = load i32, ptr %tick\n\
  %tk1 = add i32 %tk0, 1\n\
  store i32 %tk1, ptr %tick\n\
  %tk_m = and i32 %tk1, 63\n\
  %chk_inj_tick = icmp eq i32 %tk_m, 0\n\
  br i1 %chk_inj_tick, label %periodic_check, label %try_lifo\n\
periodic_check:\n\
  %p_exp = call i32 @__zil_async_timer_pop_expired(ptr %exp_buf, i32 32)\n\
  %p_has_exp = icmp sgt i32 %p_exp, 0\n\
  br i1 %p_has_exp, label %fire_timers, label %periodic_io\n\
periodic_io:\n\
{periodic_io_ir}\
periodic_inj:\n\
  %pi_w = call ptr @__zil_ws_pop_injector(i32 %wid)\n\
  %pi_ok = icmp ne ptr %pi_w, null\n\
  br i1 %pi_ok, label %periodic_inj_hit, label %try_lifo\n\
periodic_inj_hit:\n\
  %pi_slp = load atomic i32, ptr @__zil_exec_sleeping acquire, align 4\n\
  %pi_has_slp = icmp sgt i32 %pi_slp, 0\n\
  br i1 %pi_has_slp, label %periodic_inj_chk_srch, label %run_waker\n\
periodic_inj_chk_srch:\n\
  %pi_srch = load atomic i32, ptr @__zil_exec_searching acquire, align 4\n\
  %pi_no_srch = icmp eq i32 %pi_srch, 0\n\
  br i1 %pi_no_srch, label %periodic_inj_wake, label %run_waker\n\
periodic_inj_wake:\n\
  call void @__zil_async_pool_wake_sleepers(i1 false)\n\
  br label %run_waker\n\
try_lifo:\n\
  %rn = load ptr, ptr @__zil_tls_runnext\n\
  %has_rn = icmp ne ptr %rn, null\n\
  %lc = load i32, ptr %lifo\n\
  %lc_ok = icmp slt i32 %lc, 32\n\
  %take_rn = and i1 %has_rn, %lc_ok\n\
  br i1 %take_rn, label %use_lifo, label %try_local\n\
use_lifo:\n\
  store ptr null, ptr @__zil_tls_runnext\n\
  %lc1 = add i32 %lc, 1\n\
  store i32 %lc1, ptr %lifo\n\
  br label %run_waker\n\
try_local:\n\
  store i32 0, ptr %lifo\n\
  %loc_w = call ptr @__zil_ws_pop_local(i32 %wid)\n\
  %has_loc = icmp ne ptr %loc_w, null\n\
  br i1 %has_loc, label %run_waker, label %try_inj\n\
try_inj:\n\
  %inj_w = call ptr @__zil_ws_pop_injector(i32 %wid)\n\
  %has_inj = icmp ne ptr %inj_w, null\n\
  br i1 %has_inj, label %run_waker, label %try_deferred_rn\n\
try_deferred_rn:\n\
  %rn_d = load ptr, ptr @__zil_tls_runnext\n\
  %has_rn_d = icmp ne ptr %rn_d, null\n\
  br i1 %has_rn_d, label %use_deferred_rn, label %try_timers_idle\n\
use_deferred_rn:\n\
  store ptr null, ptr @__zil_tls_runnext\n\
  br label %run_waker\n\
try_timers_idle:\n\
  %i_exp = call i32 @__zil_async_timer_pop_expired(ptr %exp_buf, i32 32)\n\
  %i_has_exp = icmp sgt i32 %i_exp, 0\n\
  br i1 %i_has_exp, label %fire_timers, label %search_start\n\
fire_timers:\n\
  %n_exp = phi i32 [ %p_exp, %periodic_check ], [ %i_exp, %try_timers_idle ]\n\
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
  call void @__zil_async_waker_unpin(ptr %ew)\n\
  %fi_next = add i32 %fi, 1\n\
  br label %fire_loop\n\
search_start:\n\
  %nw = load atomic i32, ptr @__zil_exec_nworkers acquire, align 4\n\
  %srch_prev = atomicrmw add ptr @__zil_exec_searching, i32 1 acq_rel, align 4\n\
  %r0 = load i32, ptr @__zil_tls_rng\n\
  %r1 = shl i32 %r0, 13\n\
  %r2 = xor i32 %r0, %r1\n\
  %r3 = lshr i32 %r2, 17\n\
  %r4 = xor i32 %r2, %r3\n\
  %r5 = shl i32 %r4, 5\n\
  %r6 = xor i32 %r4, %r5\n\
  store i32 %r6, ptr @__zil_tls_rng\n\
  %rpos = and i32 %r6, 2147483647\n\
  %start_v = srem i32 %rpos, %nw\n\
  br label %steal_round\n\
steal_round:\n\
  %rnd = phi i32 [ 0, %search_start ], [ %rnd1, %round_next ]\n\
  %rnd_ok = icmp slt i32 %rnd, 4\n\
  br i1 %rnd_ok, label %steal_loop, label %search_fail\n\
steal_loop:\n\
  %si = phi i32 [ 0, %steal_round ], [ %si1, %steal_next ]\n\
  %smore = icmp slt i32 %si, %nw\n\
  br i1 %smore, label %steal_try, label %round_inj\n\
steal_try:\n\
  %v_sum = add i32 %start_v, %si\n\
  %v_wrap = icmp sge i32 %v_sum, %nw\n\
  %v_sub = sub i32 %v_sum, %nw\n\
  %vic = select i1 %v_wrap, i32 %v_sub, i32 %v_sum\n\
  %is_self = icmp eq i32 %vic, %wid\n\
  br i1 %is_self, label %steal_next, label %do_steal\n\
do_steal:\n\
  %sw = call ptr @__zil_ws_steal(i32 %wid, i32 %vic)\n\
  %got_s = icmp ne ptr %sw, null\n\
  br i1 %got_s, label %search_won, label %steal_next\n\
steal_next:\n\
  %si1 = add i32 %si, 1\n\
  br label %steal_loop\n\
round_inj:\n\
  %ri_w = call ptr @__zil_ws_pop_injector(i32 %wid)\n\
  %ri_ok = icmp ne ptr %ri_w, null\n\
  br i1 %ri_ok, label %search_won, label %round_next\n\
round_next:\n\
  %rnd1 = add i32 %rnd, 1\n\
  br label %steal_round\n\
search_won:\n\
  %found_w = phi ptr [ %sw, %do_steal ], [ %ri_w, %round_inj ]\n\
  %__sdec_ok = atomicrmw sub ptr @__zil_exec_searching, i32 1 acq_rel, align 4\n\
  %was_last = icmp eq i32 %__sdec_ok, 1\n\
  br i1 %was_last, label %chk_notify_next, label %run_waker\n\
chk_notify_next:\n\
  %slp_n = load atomic i32, ptr @__zil_exec_sleeping acquire, align 4\n\
  %has_slp_n = icmp sgt i32 %slp_n, 0\n\
  br i1 %has_slp_n, label %notify_next, label %run_waker\n\
notify_next:\n\
  call void @__zil_async_pool_wake_sleepers(i1 false)\n\
  br label %run_waker\n\
search_fail:\n\
  %__sdec_fail = atomicrmw sub ptr @__zil_exec_searching, i32 1 seq_cst, align 4\n\
{search_fail_io_ir}\
  call void @__zil_os_mu_lock(ptr @__zil_exec_mu)\n\
  %__slp_inc = atomicrmw add ptr @__zil_exec_sleeping, i32 1 seq_cst, align 4\n\
{cv_slp_inc}\
  %any_v = call i1 @__zil_ws_any_work_visible(i32 %nw)\n\
  br i1 %any_v, label %abort_sleep, label %chk_timer_sleep\n\
chk_timer_sleep:\n\
  %dl = call i64 @__zil_async_timer_earliest_ns()\n\
  %no_t = icmp eq i64 %dl, 9223372036854775807\n\
  br i1 %no_t, label %wait_forever, label %chk_timer_due\n\
chk_timer_due:\n\
  %now_s = call i64 @__zil_os_now_ns()\n\
  %due_now = icmp ule i64 %dl, %now_s\n\
  br i1 %due_now, label %abort_sleep, label %wait_timed\n\
wait_timed:\n\
  call void @__zil_os_cv_timedwait_ns(ptr @__zil_exec_cv, ptr @__zil_exec_mu, i64 %dl)\n\
  br label %wake_from_sleep\n\
wait_forever:\n\
  call void @__zil_os_cv_wait(ptr @__zil_exec_cv, ptr @__zil_exec_mu)\n\
  br label %wake_from_sleep\n\
abort_sleep:\n\
{cv_slp_dec_a}\
  %__slp_a = atomicrmw sub ptr @__zil_exec_sleeping, i32 1 seq_cst, align 4\n\
  call void @__zil_os_mu_unlock(ptr @__zil_exec_mu)\n\
  br label %next_work\n\
wake_from_sleep:\n\
{cv_slp_dec_d}\
  %__slp_d = atomicrmw sub ptr @__zil_exec_sleeping, i32 1 seq_cst, align 4\n\
  call void @__zil_os_mu_unlock(ptr @__zil_exec_mu)\n\
  br label %next_work\n\
run_waker:\n\
  %hd = phi ptr [ %pi_w, %periodic_inj_hit ], [ %pi_w, %periodic_inj_chk_srch ], [ %pi_w, %periodic_inj_wake ], [ %rn, %use_lifo ], [ %loc_w, %try_local ], [ %inj_w, %try_inj ], [ %rn_d, %use_deferred_rn ], [ %found_w, %search_won ], [ %found_w, %chk_notify_next ], [ %found_w, %notify_next ]{periodic_io_phi}\n\
  %wst_p = getelementptr inbounds %__zil_waker, ptr %hd, i32 0, i32 0\n\
  %__wprev = atomicrmw xchg ptr %wst_p, i32 1 seq_cst, align 4\n\
  %wkp = getelementptr inbounds %__zil_waker, ptr %hd, i32 0, i32 1\n\
  %wkind = load i32, ptr %wkp\n\
  %is_serial = icmp eq i32 %wkind, 3\n\
  %wop = getelementptr inbounds %__zil_waker, ptr %hd, i32 0, i32 3\n\
  %wowner = load ptr, ptr %wop\n\
  %se_for_tls = select i1 %is_serial, ptr %wowner, ptr null\n\
  %prev_se = call ptr @__zil_serial_exec_set_tls(ptr %se_for_tls)\n\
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
  %__r1 = call ptr @__zil_serial_exec_set_tls(ptr %prev_se)\n\
  %pcas = cmpxchg ptr %wst_p, i32 1, i32 0 acq_rel acquire\n\
  %parked = extractvalue {{ i32, i1 }} %pcas, 1\n\
  br i1 %parked, label %after_pend_parked, label %requeue\n\
after_pend_parked:\n\
  br i1 %is_serial, label %serial_park_rel, label %next_work\n\
serial_park_rel:\n\
  call void @__zil_serial_exec_release(ptr %wowner)\n\
  br label %next_work\n\
requeue:\n\
  br i1 %is_serial, label %serial_requeue, label %pool_requeue\n\
serial_requeue:\n\
  call void @__zil_serial_exec_yield(ptr %wowner, ptr %hd)\n\
  br label %next_work\n\
pool_requeue:\n\
  call void @__zil_ws_push_local_requeue(i32 %wid, ptr %hd)\n\
  br label %next_work\n\
after_done:\n\
  call void @__zil_async_task_finish(ptr %task, i32 %pst)\n\
  %__r2 = call ptr @__zil_serial_exec_set_tls(ptr %prev_se)\n\
  br i1 %is_serial, label %serial_done_rel, label %next_work\n\
serial_done_rel:\n\
  call void @__zil_serial_exec_release(ptr %wowner)\n\
  br label %next_work\n\
}}\n"
    );
}
