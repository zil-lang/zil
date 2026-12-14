//! Structured `%__zil_async_scope` and `%__zil_async_task` spawn, cooperative
//! pinned stepping, wake-driven `wait`/`cancel`/`drain`, and quiescence cleanup.
//!
//! Layout of `%__zil_async_scope` = `{ ptr head, i32 done_epoch, i32 _pad }`.
//! Layout of `%__zil_async_task`:
//! - `0: i32 state` (atomic: `0` = Running, `1` = Ready, `2` = Cancelled)
//! - `1: i32 cancel_flag` (atomic: `0` = active, `1` = cancel requested)
//! - `2: i32 pinned` (`0` = M:N pool task, `1` = cooperative owner-thread task)
//! - `3: i32 quiesced` (atomic: `0` = active, `1` = worker fully detached & safe to free)
//! - `4: i32 handle_dropped` (atomic)
//! - `5: i32 result_consumed` (`0` = owns result if Ready, `1` = moved/dropped)
//! - `6: i32 in_step` (reentrancy guard for owner-thread cooperative stepping)
//! - `7: i64 _pad`
//! - `8: ptr frame` (stackless frame or direct closure env)
//! - `9: ptr poll_fn` (`i32 (ptr %frame, ptr %res_ptr, ptr %cancel_ptr)`)
//! - `10: ptr drop_fn` (`void (ptr %frame)`)
//! - `11: ptr res_ptr` (`calloc(1, sizeof(T))` or `null`)
//! - `12: ptr res_drop_fn` (`void (ptr %res_ptr)` or `null`)
//! - `13: ptr next` (intrusive list link in owning `%__zil_async_scope`)
//! - `14: ptr scope` (back-pointer to owning `%__zil_async_scope`)
//! - `15: %__zil_waker waker`
//!
//! When `uses_bounded_async == true`, two extra fields:
//! - `16: ptr group` (owning `%__zil_async_group` or `null`)
//! - `17: i32 group_released` (atomic one-shot `0 -> 1`)

use std::fmt::Write as _;

pub(super) fn emit_defs(out: &mut String, linkage: &str, uses_bounded_async: bool) {
    let pending_ir = if uses_bounded_async {
        "  call void @__zil_async_task_mark_pending(ptr %task)\n"
    } else {
        ""
    };
    let drop_result_release_ir = if uses_bounded_async {
        "  call void @__zil_async_task_release_group(ptr %task)\n"
    } else {
        ""
    };
    let drop_handle_quiesce_ir = if uses_bounded_async {
        "  %st_dh_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 0\n\
  %st_dh0 = load atomic i32, ptr %st_dh_p acquire, align 4\n\
  %q_dh = icmp ne i32 %st_dh0, 0\n\
  br i1 %q_dh, label %quiesced, label %done\n\
quiesced:\n\
  call void @__zil_async_task_drop_result(ptr %task)\n\
  br label %done\n"
    } else {
        "  br label %done\n"
    };

    // 1. `@__zil_async_scope_new`, `@__zil_async_scope_drop`
    let _ = write!(
        out,
        "\ndefine {linkage}ptr @__zil_async_scope_new() {{\n\
entry:\n\
  %sz_p = getelementptr %__zil_async_scope, ptr null, i32 1\n\
  %sz = ptrtoint ptr %sz_p to i64\n\
  %s = call ptr @calloc(i64 1, i64 %sz)\n\
  %oom = icmp eq ptr %s, null\n\
  br i1 %oom, label %fail, label %ok\n\
fail:\n\
  call void @abort()\n\
  unreachable\n\
ok:\n\
  ret ptr %s\n\
}}\n\
define {linkage}void @__zil_async_scope_drop(ptr %scope) {{\n\
entry:\n\
  %is_null = icmp eq ptr %scope, null\n\
  br i1 %is_null, label %done, label %do_free\n\
do_free:\n\
  call void @free(ptr %scope)\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n"
    );

    // 2. `@__zil_async_task_finish(ptr %task, i32 %pst)`
    // Ordering strictly prevents use-after-free on `task` and `scope`:
    //   1) waker.sched_state = DONE
    //   2) drop_fn(frame) + mark_pending
    //   3) task->state = 1|2 (release)
    //   4) scope->done_epoch += 1 (acq_rel)
    //   5) wake_addr(&task->state, all) + wake_addr(&scope->done_epoch, all)
    //   6) task->quiesced = 1 (release)
    //   7) wake_addr(&task->quiesced, all) (pointer-value match only, never dereferences task)
    let _ = write!(
        out,
        "define internal void @__zil_async_task_finish(ptr %task, i32 %pst) {{\n\
entry:\n\
  %wst_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 15, i32 0\n\
  store atomic i32 3, ptr %wst_p release, align 4\n\
  %df_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 10\n\
  %drop_fn = load ptr, ptr %df_p\n\
  %has_df = icmp ne ptr %drop_fn, null\n\
  br i1 %has_df, label %do_drop, label %set_state\n\
do_drop:\n\
  %fr_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 8\n\
  %frame = load ptr, ptr %fr_p\n\
  call void %drop_fn(ptr %frame)\n\
  store ptr null, ptr %fr_p\n\
  br label %set_state\n\
set_state:\n\
{pending_ir}\
  %sc_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 14\n\
  %sc = load ptr, ptr %sc_p\n\
  %st_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 0\n\
  %q_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 3\n\
  %is_ready = icmp eq i32 %pst, 0\n\
  %final_st = select i1 %is_ready, i32 1, i32 2\n\
  store atomic i32 %final_st, ptr %st_p release, align 4\n\
  call void @__zil_async_wake_addr(ptr %st_p, i1 true)\n\
  %has_sc = icmp ne ptr %sc, null\n\
  br i1 %has_sc, label %wake_sc, label %mark_q\n\
wake_sc:\n\
  %ep_p = getelementptr inbounds %__zil_async_scope, ptr %sc, i32 0, i32 1\n\
  %__ep = atomicrmw add ptr %ep_p, i32 1 acq_rel, align 4\n\
  call void @__zil_async_wake_addr(ptr %ep_p, i1 true)\n\
  br label %mark_q\n\
mark_q:\n\
  store atomic i32 1, ptr %q_p release, align 4\n\
  call void @__zil_async_wake_addr(ptr %q_p, i1 true)\n\
  ret void\n\
}}\n"
    );

    // 3. `@__zil_async_task_spawn_impl` & `@__zil_async_task_spawn`
    let grp_store = if uses_bounded_async {
        "  %grp_p = getelementptr inbounds %__zil_async_task, ptr %t, i32 0, i32 16\n\
  store ptr %grp, ptr %grp_p\n"
    } else {
        ""
    };
    let spawn_sig = if uses_bounded_async {
        "define internal ptr @__zil_async_task_spawn_impl(ptr %scope, ptr %grp, i32 %pinned, ptr %frame, ptr %poll_fn, ptr %drop_fn, ptr %res_ptr, ptr %res_drop_fn)"
    } else {
        "define internal ptr @__zil_async_task_spawn_impl(ptr %scope, i32 %pinned, ptr %frame, ptr %poll_fn, ptr %drop_fn, ptr %res_ptr, ptr %res_drop_fn)"
    };
    let spawn_fwd = if uses_bounded_async {
        "  %t = call ptr @__zil_async_task_spawn_impl(ptr %scope, ptr null, i32 %pinned, ptr %frame, ptr %poll_fn, ptr %drop_fn, ptr %res_ptr, ptr %res_drop_fn)\n"
    } else {
        "  %t = call ptr @__zil_async_task_spawn_impl(ptr %scope, i32 %pinned, ptr %frame, ptr %poll_fn, ptr %drop_fn, ptr %res_ptr, ptr %res_drop_fn)\n"
    };
    let _ = write!(
        out,
        "{spawn_sig} {{\n\
entry:\n\
  %sz_p = getelementptr %__zil_async_task, ptr null, i32 1\n\
  %sz = ptrtoint ptr %sz_p to i64\n\
  %t = call ptr @calloc(i64 1, i64 %sz)\n\
  %oom = icmp eq ptr %t, null\n\
  br i1 %oom, label %fail, label %init\n\
fail:\n\
  call void @abort()\n\
  unreachable\n\
init:\n\
  %pin_p = getelementptr inbounds %__zil_async_task, ptr %t, i32 0, i32 2\n\
  store i32 %pinned, ptr %pin_p\n\
  %fr_p = getelementptr inbounds %__zil_async_task, ptr %t, i32 0, i32 8\n\
  store ptr %frame, ptr %fr_p\n\
  %pf_p = getelementptr inbounds %__zil_async_task, ptr %t, i32 0, i32 9\n\
  store ptr %poll_fn, ptr %pf_p\n\
  %df_p = getelementptr inbounds %__zil_async_task, ptr %t, i32 0, i32 10\n\
  store ptr %drop_fn, ptr %df_p\n\
  %rp_p = getelementptr inbounds %__zil_async_task, ptr %t, i32 0, i32 11\n\
  store ptr %res_ptr, ptr %rp_p\n\
  %rd_p = getelementptr inbounds %__zil_async_task, ptr %t, i32 0, i32 12\n\
  store ptr %res_drop_fn, ptr %rd_p\n\
{grp_store}\
  %w_p = getelementptr inbounds %__zil_async_task, ptr %t, i32 0, i32 15\n\
  %wst_p = getelementptr inbounds %__zil_waker, ptr %w_p, i32 0, i32 0\n\
  %wk_p = getelementptr inbounds %__zil_waker, ptr %w_p, i32 0, i32 1\n\
  %wt_p = getelementptr inbounds %__zil_waker, ptr %w_p, i32 0, i32 2\n\
  %wo_p = getelementptr inbounds %__zil_waker, ptr %w_p, i32 0, i32 3\n\
  %wsc_p = getelementptr inbounds %__zil_waker, ptr %w_p, i32 0, i32 5\n\
  store atomic i32 2, ptr %wst_p release, align 4\n\
  store i32 %pinned, ptr %wk_p\n\
  store ptr %t, ptr %wt_p\n\
  store ptr %scope, ptr %wsc_p\n\
  %hd_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 0\n\
  %old_hd = load ptr, ptr %hd_p\n\
  %nx_p = getelementptr inbounds %__zil_async_task, ptr %t, i32 0, i32 13\n\
  store ptr %old_hd, ptr %nx_p\n\
  %sc_p = getelementptr inbounds %__zil_async_task, ptr %t, i32 0, i32 14\n\
  store ptr %scope, ptr %sc_p\n\
  store ptr %t, ptr %hd_p\n\
  %is_pinned = icmp ne i32 %pinned, 0\n\
  br i1 %is_pinned, label %set_owner, label %enqueue_pool\n\
set_owner:\n\
  %cur_w = call ptr @__zil_async_cur_waker()\n\
  store ptr %cur_w, ptr %wo_p\n\
  ret ptr %t\n\
enqueue_pool:\n\
  call void @__zil_async_pool_enqueue(ptr %w_p)\n\
  ret ptr %t\n\
}}\n\
define {linkage}ptr @__zil_async_task_spawn(ptr %scope, i32 %pinned, ptr %frame, ptr %poll_fn, ptr %drop_fn, ptr %res_ptr, ptr %res_drop_fn) {{\n\
entry:\n\
{spawn_fwd}\
  ret ptr %t\n\
}}\n"
    );

    // 4. `@__zil_async_task_step_single` (non-blocking poll; drives pinned task ONLY if NOTIFIED)
    let _ = write!(
        out,
        "define {linkage}i32 @__zil_async_task_step_single(ptr %task) {{\n\
entry:\n\
  %st_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 0\n\
  %st = load atomic i32, ptr %st_p acquire, align 4\n\
  %is_run = icmp eq i32 %st, 0\n\
  br i1 %is_run, label %check_pin, label %check_q\n\
check_q:\n\
  %q_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 3\n\
  %qv = load atomic i32, ptr %q_p acquire, align 4\n\
  %is_q = icmp ne i32 %qv, 0\n\
  br i1 %is_q, label %ret_done, label %still_running\n\
ret_done:\n\
  ret i32 %st\n\
check_pin:\n\
  %pin_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 2\n\
  %pin = load i32, ptr %pin_p\n\
  %is_pinned = icmp ne i32 %pin, 0\n\
  br i1 %is_pinned, label %check_reent, label %still_running\n\
check_reent:\n\
  %is_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 6\n\
  %in_s = load i32, ptr %is_p\n\
  %busy = icmp ne i32 %in_s, 0\n\
  br i1 %busy, label %still_running, label %try_claim\n\
try_claim:\n\
  %w_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 15\n\
  %wst_p = getelementptr inbounds %__zil_waker, ptr %w_p, i32 0, i32 0\n\
  %cas = cmpxchg ptr %wst_p, i32 2, i32 1 acq_rel acquire\n\
  %claimed = extractvalue {{ i32, i1 }} %cas, 1\n\
  br i1 %claimed, label %do_poll, label %still_running\n\
do_poll:\n\
  store i32 1, ptr %is_p\n\
  %cf_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 1\n\
  %fr_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 8\n\
  %pf_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 9\n\
  %rp_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 11\n\
  %frame = load ptr, ptr %fr_p\n\
  %poll_fn = load ptr, ptr %pf_p\n\
  %res_ptr = load ptr, ptr %rp_p\n\
  %prev_w = load ptr, ptr @__zil_tls_cur_waker\n\
  store ptr %w_p, ptr @__zil_tls_cur_waker\n\
  %pst = call i32 %poll_fn(ptr %frame, ptr %res_ptr, ptr %cf_p)\n\
  store ptr %prev_w, ptr @__zil_tls_cur_waker\n\
  store i32 0, ptr %is_p\n\
  %is_pend = icmp eq i32 %pst, 1\n\
  br i1 %is_pend, label %pin_pend, label %pin_done\n\
pin_pend:\n\
  %__pcas = cmpxchg ptr %wst_p, i32 1, i32 0 acq_rel acquire\n\
  ret i32 0\n\
pin_done:\n\
  call void @__zil_async_task_finish(ptr %task, i32 %pst)\n\
  %is_r = icmp eq i32 %pst, 0\n\
  %fst = select i1 %is_r, i32 1, i32 2\n\
  ret i32 %fst\n\
still_running:\n\
  ret i32 0\n\
}}\n\
define {linkage}i1 @__zil_async_task_is_ready(ptr %task) {{\n\
entry:\n\
  %st_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 0\n\
  %st = load atomic i32, ptr %st_p acquire, align 4\n\
  %done = icmp ne i32 %st, 0\n\
  br i1 %done, label %ret_true, label %chk_pin\n\
chk_pin:\n\
  %pin_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 2\n\
  %pin = load i32, ptr %pin_p\n\
  %is_pin = icmp ne i32 %pin, 0\n\
  br i1 %is_pin, label %step_pin, label %ret_false\n\
step_pin:\n\
  %pst = call i32 @__zil_async_task_step_single(ptr %task)\n\
  %p_done = icmp ne i32 %pst, 0\n\
  ret i1 %p_done\n\
ret_true:\n\
  ret i1 true\n\
ret_false:\n\
  ret i1 false\n\
}}\n"
    );

    // 5. `@__zil_async_scope_step_pinned(ptr %scope, ptr %skip) -> i1`
    //    Returns `true` if any pinned child remains NOTIFIED (needs another turn).
    let _ = write!(
        out,
        "define internal i1 @__zil_async_scope_step_pinned(ptr %scope, ptr %skip) {{\n\
entry:\n\
  %is_null = icmp eq ptr %scope, null\n\
  br i1 %is_null, label %ret_false, label %start\n\
start:\n\
  %hd_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 0\n\
  %hd = load ptr, ptr %hd_p\n\
  br label %loop\n\
loop:\n\
  %cur = phi ptr [ %hd, %start ], [ %next, %advance ]\n\
  %more_pin = phi i1 [ false, %start ], [ %mp_next, %advance ]\n\
  %end = icmp eq ptr %cur, null\n\
  br i1 %end, label %done, label %visit\n\
visit:\n\
  %nx_p = getelementptr inbounds %__zil_async_task, ptr %cur, i32 0, i32 13\n\
  %next = load ptr, ptr %nx_p\n\
  %is_skip = icmp eq ptr %cur, %skip\n\
  br i1 %is_skip, label %advance, label %check_p\n\
check_p:\n\
  %pin_p = getelementptr inbounds %__zil_async_task, ptr %cur, i32 0, i32 2\n\
  %pin = load i32, ptr %pin_p\n\
  %is_p = icmp ne i32 %pin, 0\n\
  br i1 %is_p, label %do_step, label %advance\n\
do_step:\n\
  %st = call i32 @__zil_async_task_step_single(ptr %cur)\n\
  %still = icmp eq i32 %st, 0\n\
  br i1 %still, label %chk_notified, label %advance\n\
chk_notified:\n\
  %wst_p = getelementptr inbounds %__zil_async_task, ptr %cur, i32 0, i32 15, i32 0\n\
  %wst = load atomic i32, ptr %wst_p acquire, align 4\n\
  %is_n = icmp eq i32 %wst, 2\n\
  %mp_upd = or i1 %more_pin, %is_n\n\
  br label %advance\n\
advance:\n\
  %mp_next = phi i1 [ %more_pin, %visit ], [ %more_pin, %check_p ], [ %more_pin, %do_step ], [ %mp_upd, %chk_notified ]\n\
  br label %loop\n\
done:\n\
  ret i1 %more_pin\n\
ret_false:\n\
  ret i1 false\n\
}}\n"
    );

    // 6. `@__zil_async_task_step(ptr %task, ptr %node) -> i32`
    //    Wake-driven step for `Task.wait` / `Task.cancel`: parks `node` on `&task->state`
    //    (or `&task->quiesced`) when still running, zero spinning.
    let _ = write!(
        out,
        "define {linkage}i32 @__zil_async_task_step(ptr %task, ptr %node) {{\n\
entry:\n\
  call void @__zil_async_node_disarm(ptr %node)\n\
  br label %retry\n\
retry:\n\
  %st = call i32 @__zil_async_task_step_single(ptr %task)\n\
  %is_run = icmp eq i32 %st, 0\n\
  br i1 %is_run, label %step_sibs, label %done\n\
step_sibs:\n\
  %sc_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 14\n\
  %sc = load ptr, ptr %sc_p\n\
  %sib_n = call i1 @__zil_async_scope_step_pinned(ptr %sc, ptr %task)\n\
  %st_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 0\n\
  %st2 = load atomic i32, ptr %st_p acquire, align 4\n\
  %s2_zero = icmp eq i32 %st2, 0\n\
  br i1 %s2_zero, label %chk_pin_self, label %park_quiesce\n\
chk_pin_self:\n\
  %pin_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 2\n\
  %pin = load i32, ptr %pin_p\n\
  %is_pin = icmp ne i32 %pin, 0\n\
  br i1 %is_pin, label %chk_self_n, label %chk_sib_n\n\
chk_self_n:\n\
  %wst_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 15, i32 0\n\
  %wst = load atomic i32, ptr %wst_p acquire, align 4\n\
  %self_n = icmp eq i32 %wst, 2\n\
  %any_n = or i1 %self_n, %sib_n\n\
  br i1 %any_n, label %yield_turn, label %park_state\n\
chk_sib_n:\n\
  br i1 %sib_n, label %yield_turn, label %park_state\n\
yield_turn:\n\
  call void @__zil_async_yield_cur()\n\
  ret i32 0\n\
park_state:\n\
  %pk = call i32 @__zil_async_park_i32(ptr %node, ptr %st_p, i32 0, ptr null)\n\
  %pk_chg = icmp eq i32 %pk, 0\n\
  br i1 %pk_chg, label %retry, label %ret_zero\n\
park_quiesce:\n\
  %q_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 3\n\
  %pkq = call i32 @__zil_async_park_i32(ptr %node, ptr %q_p, i32 0, ptr null)\n\
  %pkq_chg = icmp eq i32 %pkq, 0\n\
  br i1 %pkq_chg, label %retry, label %ret_zero\n\
ret_zero:\n\
  ret i32 0\n\
done:\n\
  ret i32 %st\n\
}}\n"
    );

    // 7. `@__zil_async_task_scope_epoch` & `@__zil_async_task_wait_scope` (for TaskSet/try_join)
    let _ = write!(
        out,
        "define {linkage}i32 @__zil_async_task_scope_epoch(ptr %task) {{\n\
entry:\n\
  %sc_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 14\n\
  %sc = load ptr, ptr %sc_p\n\
  %ep_p = getelementptr inbounds %__zil_async_scope, ptr %sc, i32 0, i32 1\n\
  %ep = load atomic i32, ptr %ep_p acquire, align 4\n\
  ret i32 %ep\n\
}}\n\
define {linkage}i32 @__zil_async_task_wait_scope(ptr %task, i32 %expected, ptr %node, ptr %cancel_ptr) {{\n\
entry:\n\
  call void @__zil_async_node_disarm(ptr %node)\n\
  %sc_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 14\n\
  %sc = load ptr, ptr %sc_p\n\
  %any_p = call i1 @__zil_async_scope_step_pinned(ptr %sc, ptr null)\n\
  br i1 %any_p, label %yield_p, label %do_park\n\
yield_p:\n\
  call void @__zil_async_yield_cur()\n\
  ret i32 1\n\
do_park:\n\
  %ep_p = getelementptr inbounds %__zil_async_scope, ptr %sc, i32 0, i32 1\n\
  %r = call i32 @__zil_async_park_i32(ptr %node, ptr %ep_p, i32 %expected, ptr %cancel_ptr)\n\
  ret i32 %r\n\
}}\n"
    );

    // 8. `@__zil_async_task_cancel_req`, `@__zil_async_task_drop_handle`, `@__zil_async_task_drop_result`
    let _ = write!(
        out,
        "@__zil_tls_cancel_depth = internal thread_local global i32 0\n\
define {linkage}void @__zil_async_task_cancel_req(ptr %task) {{\n\
entry:\n\
  %is_null = icmp eq ptr %task, null\n\
  br i1 %is_null, label %done, label %set\n\
set:\n\
  %cf_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 1\n\
  %__cprev = atomicrmw xchg ptr %cf_p, i32 1 seq_cst, align 4\n\
  %st_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 0\n\
  %st0 = load atomic i32, ptr %st_p acquire, align 4\n\
  %already_done = icmp ne i32 %st0, 0\n\
  br i1 %already_done, label %done, label %chk_inline\n\
chk_inline:\n\
  %w_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 15\n\
  %pin_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 2\n\
  %pin = load i32, ptr %pin_p\n\
  %is_movable = icmp eq i32 %pin, 0\n\
  %depth = load i32, ptr @__zil_tls_cancel_depth\n\
  %depth_ok = icmp slt i32 %depth, 8\n\
  %can_inline = and i1 %is_movable, %depth_ok\n\
  br i1 %can_inline, label %try_claim, label %fallback_wake\n\
try_claim:\n\
  %wst_p = getelementptr inbounds %__zil_waker, ptr %w_p, i32 0, i32 0\n\
  %cas = cmpxchg ptr %wst_p, i32 0, i32 1 acq_rel acquire\n\
  %claimed = extractvalue {{ i32, i1 }} %cas, 1\n\
  br i1 %claimed, label %do_inline, label %fallback_wake\n\
do_inline:\n\
  %depth1 = add i32 %depth, 1\n\
  store i32 %depth1, ptr @__zil_tls_cancel_depth\n\
  %fr_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 8\n\
  %pf_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 9\n\
  %rp_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 11\n\
  %frame = load ptr, ptr %fr_p\n\
  %poll_fn = load ptr, ptr %pf_p\n\
  %res_ptr = load ptr, ptr %rp_p\n\
  %prev_w = load ptr, ptr @__zil_tls_cur_waker\n\
  store ptr %w_p, ptr @__zil_tls_cur_waker\n\
  %pst = call i32 %poll_fn(ptr %frame, ptr %res_ptr, ptr %cf_p)\n\
  store ptr %prev_w, ptr @__zil_tls_cur_waker\n\
  store i32 %depth, ptr @__zil_tls_cancel_depth\n\
  %is_pend = icmp eq i32 %pst, 1\n\
  br i1 %is_pend, label %inline_pend, label %inline_done\n\
inline_pend:\n\
  %pcas = cmpxchg ptr %wst_p, i32 1, i32 0 acq_rel acquire\n\
  %parked = extractvalue {{ i32, i1 }} %pcas, 1\n\
  br i1 %parked, label %done, label %inline_requeue\n\
inline_requeue:\n\
  call void @__zil_async_pool_enqueue(ptr %w_p)\n\
  br label %done\n\
inline_done:\n\
  call void @__zil_async_task_finish(ptr %task, i32 %pst)\n\
  br label %done\n\
fallback_wake:\n\
  call void @__zil_async_waker_wake(ptr %w_p)\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n\
define {linkage}void @__zil_async_task_drop_handle(ptr %task) {{\n\
entry:\n\
  %is_null = icmp eq ptr %task, null\n\
  br i1 %is_null, label %done, label %set\n\
set:\n\
  %hd_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 4\n\
  store atomic i32 1, ptr %hd_p release, align 4\n\
{drop_handle_quiesce_ir}\
done:\n\
  ret void\n\
}}\n\
define {linkage}void @__zil_async_task_drop_result(ptr %task) {{\n\
entry:\n\
  %st_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 0\n\
  %st = load atomic i32, ptr %st_p acquire, align 4\n\
  %is_ready = icmp eq i32 %st, 1\n\
  br i1 %is_ready, label %check_cons, label %done\n\
check_cons:\n\
  %rc_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 5\n\
  %rc = load i32, ptr %rc_p\n\
  %unclaimed = icmp eq i32 %rc, 0\n\
  br i1 %unclaimed, label %do_drop, label %done\n\
do_drop:\n\
  store i32 1, ptr %rc_p\n\
  %rd_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 12\n\
  %rd = load ptr, ptr %rd_p\n\
  %has_rd = icmp ne ptr %rd, null\n\
  br i1 %has_rd, label %call_rd, label %done\n\
call_rd:\n\
  %rp_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 11\n\
  %rp = load ptr, ptr %rp_p\n\
  call void %rd(ptr %rp)\n\
  br label %done\n\
done:\n\
{drop_result_release_ir}\
  ret void\n\
}}\n"
    );

    // 9. `@__zil_async_scope_cancel_all` & `@__zil_async_scope_poll_drain(ptr %scope, ptr %node)`
    let _ = write!(
        out,
        "define {linkage}void @__zil_async_scope_cancel_all(ptr %scope) {{\n\
entry:\n\
  %is_null = icmp eq ptr %scope, null\n\
  br i1 %is_null, label %done, label %pass1_start\n\
pass1_start:\n\
  %hd_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 0\n\
  %hd = load ptr, ptr %hd_p\n\
  br label %pass1_loop\n\
pass1_loop:\n\
  %c1 = phi ptr [ %hd, %pass1_start ], [ %n1, %pass1_step ]\n\
  %e1 = icmp eq ptr %c1, null\n\
  br i1 %e1, label %pass2_loop, label %pass1_step\n\
pass1_step:\n\
  %cf1_p = getelementptr inbounds %__zil_async_task, ptr %c1, i32 0, i32 1\n\
  %__p1 = atomicrmw xchg ptr %cf1_p, i32 1 seq_cst, align 4\n\
  %nx1_p = getelementptr inbounds %__zil_async_task, ptr %c1, i32 0, i32 13\n\
  %n1 = load ptr, ptr %nx1_p\n\
  br label %pass1_loop\n\
pass2_loop:\n\
  %cur = phi ptr [ %hd, %pass1_loop ], [ %next, %step ]\n\
  %end = icmp eq ptr %cur, null\n\
  br i1 %end, label %done, label %step\n\
step:\n\
  call void @__zil_async_task_cancel_req(ptr %cur)\n\
  %nx_p = getelementptr inbounds %__zil_async_task, ptr %cur, i32 0, i32 13\n\
  %next = load ptr, ptr %nx_p\n\
  br label %pass2_loop\n\
done:\n\
  ret void\n\
}}\n\
define {linkage}i1 @__zil_async_scope_poll_drain(ptr %scope, ptr %node) {{\n\
entry:\n\
  call void @__zil_async_node_disarm(ptr %node)\n\
  %is_null = icmp eq ptr %scope, null\n\
  br i1 %is_null, label %ret_true, label %start\n\
start:\n\
  %hd_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 0\n\
  %ep_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 1\n\
  br label %retry\n\
retry:\n\
  %hd = load ptr, ptr %hd_p\n\
  %empty = icmp eq ptr %hd, null\n\
  br i1 %empty, label %ret_true, label %scan_begin\n\
scan_begin:\n\
  %ep = load atomic i32, ptr %ep_p acquire, align 4\n\
  br label %step_loop\n\
step_loop:\n\
  %cur = phi ptr [ %hd, %scan_begin ], [ %next, %step_tail ]\n\
  %any = phi i1 [ false, %scan_begin ], [ %any_next, %step_tail ]\n\
  %any_pin_n = phi i1 [ false, %scan_begin ], [ %apn_next, %step_tail ]\n\
  %unq_task = phi ptr [ null, %scan_begin ], [ %unq_next, %step_tail ]\n\
  %run_task = phi ptr [ null, %scan_begin ], [ %run_next, %step_tail ]\n\
  %end = icmp eq ptr %cur, null\n\
  br i1 %end, label %after_step, label %step_body\n\
step_body:\n\
  %st = call i32 @__zil_async_task_step_single(ptr %cur)\n\
  %run = icmp eq i32 %st, 0\n\
  %any_next = or i1 %any, %run\n\
  br i1 %run, label %chk_run_kind, label %step_tail\n\
chk_run_kind:\n\
  %cst_p = getelementptr inbounds %__zil_async_task, ptr %cur, i32 0, i32 0\n\
  %cst = load atomic i32, ptr %cst_p acquire, align 4\n\
  %is_unq = icmp ne i32 %cst, 0\n\
  %unq_upd = select i1 %is_unq, ptr %cur, ptr %unq_task\n\
  %is_still_run = icmp eq i32 %cst, 0\n\
  %no_rt = icmp eq ptr %run_task, null\n\
  %take_rt = and i1 %is_still_run, %no_rt\n\
  %run_upd = select i1 %take_rt, ptr %cur, ptr %run_task\n\
  %pin_p = getelementptr inbounds %__zil_async_task, ptr %cur, i32 0, i32 2\n\
  %pin = load i32, ptr %pin_p\n\
  %is_pin = icmp ne i32 %pin, 0\n\
  br i1 %is_pin, label %chk_pin_n, label %step_tail\n\
chk_pin_n:\n\
  %wst_p = getelementptr inbounds %__zil_async_task, ptr %cur, i32 0, i32 15, i32 0\n\
  %wst = load atomic i32, ptr %wst_p acquire, align 4\n\
  %is_n = icmp eq i32 %wst, 2\n\
  %apn_upd = or i1 %any_pin_n, %is_n\n\
  br label %step_tail\n\
step_tail:\n\
  %apn_next = phi i1 [ %any_pin_n, %step_body ], [ %any_pin_n, %chk_run_kind ], [ %apn_upd, %chk_pin_n ]\n\
  %unq_next = phi ptr [ %unq_task, %step_body ], [ %unq_upd, %chk_run_kind ], [ %unq_upd, %chk_pin_n ]\n\
  %run_next = phi ptr [ %run_task, %step_body ], [ %run_upd, %chk_run_kind ], [ %run_upd, %chk_pin_n ]\n\
  %nx_p = getelementptr inbounds %__zil_async_task, ptr %cur, i32 0, i32 13\n\
  %next = load ptr, ptr %nx_p\n\
  br label %step_loop\n\
after_step:\n\
  br i1 %any, label %need_wait, label %free_loop\n\
need_wait:\n\
  br i1 %any_pin_n, label %yield_turn, label %chk_unq\n\
yield_turn:\n\
  call void @__zil_async_yield_cur()\n\
  ret i1 false\n\
chk_unq:\n\
  %has_unq = icmp ne ptr %unq_task, null\n\
  br i1 %has_unq, label %park_unq, label %chk_rt\n\
park_unq:\n\
  %uq_p = getelementptr inbounds %__zil_async_task, ptr %unq_task, i32 0, i32 3\n\
  %pku = call i32 @__zil_async_park_i32(ptr %node, ptr %uq_p, i32 0, ptr null)\n\
  %pku_chg = icmp eq i32 %pku, 0\n\
  br i1 %pku_chg, label %retry, label %ret_false\n\
chk_rt:\n\
  %has_rt = icmp ne ptr %run_task, null\n\
  br i1 %has_rt, label %park_rt, label %park_ep\n\
park_rt:\n\
  %rt_st_p = getelementptr inbounds %__zil_async_task, ptr %run_task, i32 0, i32 0\n\
  %pkr = call i32 @__zil_async_park_i32(ptr %node, ptr %rt_st_p, i32 0, ptr null)\n\
  %pkr_chg = icmp eq i32 %pkr, 0\n\
  br i1 %pkr_chg, label %retry, label %ret_false\n\
park_ep:\n\
  %pk = call i32 @__zil_async_park_i32(ptr %node, ptr %ep_p, i32 %ep, ptr null)\n\
  %pk_chg = icmp eq i32 %pk, 0\n\
  br i1 %pk_chg, label %retry, label %ret_false\n\
free_loop:\n\
  %fcur = phi ptr [ %hd, %after_step ], [ %fnext, %free_body ]\n\
  %fend = icmp eq ptr %fcur, null\n\
  br i1 %fend, label %clear_head, label %free_body\n\
free_body:\n\
  %fnx_p = getelementptr inbounds %__zil_async_task, ptr %fcur, i32 0, i32 13\n\
  %fnext = load ptr, ptr %fnx_p\n\
  call void @__zil_async_task_drop_result(ptr %fcur)\n\
  %rp_p = getelementptr inbounds %__zil_async_task, ptr %fcur, i32 0, i32 11\n\
  %rp = load ptr, ptr %rp_p\n\
  call void @free(ptr %rp)\n\
  call void @free(ptr %fcur)\n\
  br label %free_loop\n\
clear_head:\n\
  store ptr null, ptr %hd_p\n\
  br label %ret_true\n\
ret_false:\n\
  ret i1 false\n\
ret_true:\n\
  ret i1 true\n\
}}\n"
    );
}
