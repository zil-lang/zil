//! LLVM 23 IR runtime helpers for stackless structured concurrency
//! (`zil_async.md §4–§7, §10.1–§10.2`).
//!
//! Emitted only when `CodegenReachability::uses_stackless_async` is true so
//! non-async programs pay zero code-size or runtime overhead (`§10.2`).

use std::fmt::Write as _;

/// Emits cross-CGU `declare` prototypes for the stackless structured-concurrency
/// runtime helpers.
pub(super) fn emit_stackless_async_runtime_decls(out: &mut String, uses_bounded_async: bool) {
    out.push_str("declare ptr @__zil_async_scope_new()\n");
    out.push_str("declare void @__zil_async_scope_drop(ptr)\n");
    out.push_str("declare ptr @__zil_async_task_spawn(ptr, i32, ptr, ptr, ptr, ptr, ptr)\n");
    out.push_str("declare i32 @__zil_async_task_step_single(ptr)\n");
    out.push_str("declare void @__zil_async_scope_step_pinned(ptr, ptr)\n");
    out.push_str("declare i32 @__zil_async_task_step(ptr)\n");
    out.push_str("declare void @__zil_async_task_cancel_req(ptr)\n");
    out.push_str("declare void @__zil_async_task_drop_handle(ptr)\n");
    out.push_str("declare void @__zil_async_task_drop_result(ptr)\n");
    out.push_str("declare void @__zil_async_scope_cancel_all(ptr)\n");
    out.push_str("declare i1 @__zil_async_scope_poll_drain(ptr)\n");
    out.push_str("declare ptr @__zil_async_blocking_spawn(ptr, ptr, ptr, ptr)\n");
    out.push_str("declare i1 @__zil_async_blocking_poll(ptr)\n");
    out.push_str("declare void @__zil_async_blocking_finish(ptr, i1)\n");
    if uses_bounded_async {
        out.push_str("declare ptr @__zil_async_group_new(i64)\n");
        out.push_str("declare void @__zil_async_group_drop(ptr)\n");
        out.push_str("declare i64 @__zil_async_group_capacity(ptr)\n");
        out.push_str("declare i64 @__zil_async_group_available(ptr)\n");
        out.push_str("declare ptr @__zil_async_group_try_reserve(ptr)\n");
        out.push_str("declare void @__zil_async_reservation_drop(ptr)\n");
        out.push_str(
            "declare ptr @__zil_async_task_spawn_reserved(ptr, ptr, i32, ptr, ptr, ptr, ptr, ptr)\n",
        );
        out.push_str("declare void @__zil_async_task_release_group(ptr)\n");
    }
}

/// Emits LLVM 23 IR definitions for the Linux and Windows host runtime helpers.
///
/// Layout of `%__zil_async_scope` = `{ ptr head }`.
/// Layout of `%__zil_async_task`:
/// - `0: i32 state` (atomic: `0` = Running, `1` = Ready, `2` = Cancelled)
/// - `1: i32 cancel_flag` (atomic: `0` = active, `1` = cancel requested)
/// - `2: i32 pinned` (`0` = OS worker thread, `1` = cooperative owner-thread)
/// - `3: i32 thread_joined` (`0` = OS thread needs join, `1` = joined/none)
/// - `4: i32 handle_dropped` (atomic)
/// - `5: i32 result_consumed` (`0` = owns result if Ready, `1` = moved/dropped)
/// - `6: i32 in_step` (reentrancy guard for owner-thread cooperative stepping)
/// - `7: i64 os_thread` (`pthread_t` on Linux, `ptrtoint HANDLE` on Windows)
/// - `8: ptr frame` (stackless frame or direct closure env)
/// - `9: ptr poll_fn` (`i32 (ptr %frame, ptr %res_ptr, ptr %cancel_ptr)`)
/// - `10: ptr drop_fn` (`void (ptr %frame)`)
/// - `11: ptr res_ptr` (`calloc(1, sizeof(T))` or `null`)
/// - `12: ptr res_drop_fn` (`void (ptr %res_ptr)` or `null`)
/// - `13: ptr next` (intrusive list link in owning `%__zil_async_scope`)
/// - `14: ptr scope` (back-pointer to owning `%__zil_async_scope`)
///
/// When `uses_bounded_async == true` (`spec/async.md §4.5–§4.6, §10.2`), two extra fields:
/// - `15: ptr group` (owning `%__zil_async_group` or `null` for unbounded tasks)
/// - `16: i32 group_released` (atomic guard `0 -> 1` ensuring one-shot capacity return)
pub(super) fn emit_stackless_async_runtime_defs(
    out: &mut String,
    linkage: &str,
    is_windows: bool,
    uses_bounded_async: bool,
) {
    let yield_call = if is_windows {
        "  call void @Sleep(i32 0)\n"
    } else {
        "  %__yr = call i32 @sched_yield()\n"
    };

    // 1. `@__zil_async_scope_new` & `@__zil_async_scope_drop`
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

    // 2. `@__zil_async_worker_entry` (OS thread entry for movable `go` tasks)
    let (worker_ret_ty, worker_ret_val) = if is_windows {
        ("i32", "i32 0")
    } else {
        ("ptr", "ptr null")
    };
    let worker_pending_ir = if uses_bounded_async {
        "  call void @__zil_async_task_mark_pending(ptr %task)\n"
    } else {
        ""
    };
    let _ = write!(
        out,
        "define internal {worker_ret_ty} @__zil_async_worker_entry(ptr %task) {{\n\
entry:\n\
  %st_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 0\n\
  %cf_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 1\n\
  %fr_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 8\n\
  %pf_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 9\n\
  %df_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 10\n\
  %rp_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 11\n\
  %frame = load ptr, ptr %fr_p\n\
  %poll_fn = load ptr, ptr %pf_p\n\
  %drop_fn = load ptr, ptr %df_p\n\
  %res_ptr = load ptr, ptr %rp_p\n\
  br label %poll_loop\n\
poll_loop:\n\
  %pst = call i32 %poll_fn(ptr %frame, ptr %res_ptr, ptr %cf_p)\n\
  %is_pend = icmp eq i32 %pst, 1\n\
  br i1 %is_pend, label %yield_bb, label %finish\n\
yield_bb:\n\
{yield_call}\
  br label %poll_loop\n\
finish:\n\
  %has_df = icmp ne ptr %drop_fn, null\n\
  br i1 %has_df, label %do_drop, label %set_state\n\
do_drop:\n\
  call void %drop_fn(ptr %frame)\n\
  store ptr null, ptr %fr_p\n\
  br label %set_state\n\
set_state:\n\
{worker_pending_ir}\
  %is_ready = icmp eq i32 %pst, 0\n\
  %final_st = select i1 %is_ready, i32 1, i32 2\n\
  store atomic i32 %final_st, ptr %st_p release, align 4\n\
  ret {worker_ret_val}\n\
}}\n"
    );

    // 3. `@__zil_async_task_spawn` (and optional `@__zil_async_task_spawn_reserved`)
    let spawn_thread_ir = if is_windows {
        "  %h = call ptr @_beginthreadex(ptr null, i32 0, ptr @__zil_async_worker_entry, ptr %t, i32 0, ptr null)\n\
  %tok = icmp ne ptr %h, null\n\
  br i1 %tok, label %save_tid, label %fallback_pin\n\
save_tid:\n\
  %hi = ptrtoint ptr %h to i64\n\
  %tid_p = getelementptr inbounds %__zil_async_task, ptr %t, i32 0, i32 7\n\
  store i64 %hi, ptr %tid_p\n\
  br label %done\n"
    } else {
        "  %tid_p = getelementptr inbounds %__zil_async_task, ptr %t, i32 0, i32 7\n\
  %rc = call i32 @pthread_create(ptr %tid_p, ptr null, ptr @__zil_async_worker_entry, ptr %t)\n\
  %tok = icmp eq i32 %rc, 0\n\
  br i1 %tok, label %done, label %fallback_pin\n"
    };
    if uses_bounded_async {
        let _ = write!(
            out,
            "define internal ptr @__zil_async_task_spawn_impl(ptr %scope, ptr %grp, i32 %pinned, ptr %frame, ptr %poll_fn, ptr %drop_fn, ptr %res_ptr, ptr %res_drop_fn) {{\n\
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
  %tj_p = getelementptr inbounds %__zil_async_task, ptr %t, i32 0, i32 3\n\
  store i32 %pinned, ptr %tj_p\n\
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
  %grp_p = getelementptr inbounds %__zil_async_task, ptr %t, i32 0, i32 15\n\
  store ptr %grp, ptr %grp_p\n\
  %hd_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 0\n\
  %old_hd = load ptr, ptr %hd_p\n\
  %nx_p = getelementptr inbounds %__zil_async_task, ptr %t, i32 0, i32 13\n\
  store ptr %old_hd, ptr %nx_p\n\
  %sc_p = getelementptr inbounds %__zil_async_task, ptr %t, i32 0, i32 14\n\
  store ptr %scope, ptr %sc_p\n\
  store ptr %t, ptr %hd_p\n\
  %is_pinned = icmp ne i32 %pinned, 0\n\
  br i1 %is_pinned, label %done, label %spawn_os\n\
spawn_os:\n\
{spawn_thread_ir}\
fallback_pin:\n\
  store i32 1, ptr %pin_p\n\
  store i32 1, ptr %tj_p\n\
  br label %done\n\
done:\n\
  ret ptr %t\n\
}}\n\
define {linkage}ptr @__zil_async_task_spawn(ptr %scope, i32 %pinned, ptr %frame, ptr %poll_fn, ptr %drop_fn, ptr %res_ptr, ptr %res_drop_fn) {{\n\
entry:\n\
  %t = call ptr @__zil_async_task_spawn_impl(ptr %scope, ptr null, i32 %pinned, ptr %frame, ptr %poll_fn, ptr %drop_fn, ptr %res_ptr, ptr %res_drop_fn)\n\
  ret ptr %t\n\
}}\n"
        );
    } else {
        let _ = write!(
            out,
            "define {linkage}ptr @__zil_async_task_spawn(ptr %scope, i32 %pinned, ptr %frame, ptr %poll_fn, ptr %drop_fn, ptr %res_ptr, ptr %res_drop_fn) {{\n\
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
  %tj_p = getelementptr inbounds %__zil_async_task, ptr %t, i32 0, i32 3\n\
  store i32 %pinned, ptr %tj_p\n\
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
  %hd_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 0\n\
  %old_hd = load ptr, ptr %hd_p\n\
  %nx_p = getelementptr inbounds %__zil_async_task, ptr %t, i32 0, i32 13\n\
  store ptr %old_hd, ptr %nx_p\n\
  %sc_p = getelementptr inbounds %__zil_async_task, ptr %t, i32 0, i32 14\n\
  store ptr %scope, ptr %sc_p\n\
  store ptr %t, ptr %hd_p\n\
  %is_pinned = icmp ne i32 %pinned, 0\n\
  br i1 %is_pinned, label %done, label %spawn_os\n\
spawn_os:\n\
{spawn_thread_ir}\
fallback_pin:\n\
  store i32 1, ptr %pin_p\n\
  store i32 1, ptr %tj_p\n\
  br label %done\n\
done:\n\
  ret ptr %t\n\
}}\n"
        );
    }

    // 4. `@__zil_async_task_step_single`
    let join_thread_ir = if is_windows {
        "  %tid_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 7\n\
  %hi = load i64, ptr %tid_p\n\
  %h = inttoptr i64 %hi to ptr\n\
  %wrc = call i32 @WaitForSingleObject(ptr %h, i32 -1)\n\
  %crc = call i32 @CloseHandle(ptr %h)\n\
  store i32 1, ptr %tj_p\n\
  ret i32 %st\n"
    } else {
        "  %tid_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 7\n\
  %tid = load i64, ptr %tid_p\n\
  %jrc = call i32 @pthread_join(i64 %tid, ptr null)\n\
  store i32 1, ptr %tj_p\n\
  ret i32 %st\n"
    };
    let _ = write!(
        out,
        "define {linkage}i32 @__zil_async_task_step_single(ptr %task) {{\n\
entry:\n\
  %st_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 0\n\
  %st = load atomic i32, ptr %st_p acquire, align 4\n\
  %is_run = icmp eq i32 %st, 0\n\
  br i1 %is_run, label %check_pin, label %check_join\n\
check_pin:\n\
  %pin_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 2\n\
  %pin = load i32, ptr %pin_p\n\
  %is_pinned = icmp ne i32 %pin, 0\n\
  br i1 %is_pinned, label %check_reent, label %still_running\n\
check_reent:\n\
  %is_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 6\n\
  %in_s = load i32, ptr %is_p\n\
  %busy = icmp ne i32 %in_s, 0\n\
  br i1 %busy, label %still_running, label %do_poll\n\
do_poll:\n\
  store i32 1, ptr %is_p\n\
  %cf_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 1\n\
  %fr_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 8\n\
  %pf_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 9\n\
  %df_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 10\n\
  %rp_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 11\n\
  %frame = load ptr, ptr %fr_p\n\
  %poll_fn = load ptr, ptr %pf_p\n\
  %res_ptr = load ptr, ptr %rp_p\n\
  %pst = call i32 %poll_fn(ptr %frame, ptr %res_ptr, ptr %cf_p)\n\
  store i32 0, ptr %is_p\n\
  %is_pend = icmp eq i32 %pst, 1\n\
  br i1 %is_pend, label %still_running, label %pin_done\n\
pin_done:\n\
  %drop_fn = load ptr, ptr %df_p\n\
  %has_df = icmp ne ptr %drop_fn, null\n\
  br i1 %has_df, label %pin_drop, label %pin_store\n\
pin_drop:\n\
  call void %drop_fn(ptr %frame)\n\
  store ptr null, ptr %fr_p\n\
  br label %pin_store\n\
pin_store:\n\
{worker_pending_ir}\
  %is_ready = icmp eq i32 %pst, 0\n\
  %final_st = select i1 %is_ready, i32 1, i32 2\n\
  store atomic i32 %final_st, ptr %st_p release, align 4\n\
  ret i32 %final_st\n\
still_running:\n\
  ret i32 0\n\
check_join:\n\
  %tj_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 3\n\
  %tj = load i32, ptr %tj_p\n\
  %joined = icmp ne i32 %tj, 0\n\
  br i1 %joined, label %ret_done, label %do_join\n\
do_join:\n\
{join_thread_ir}\
ret_done:\n\
  ret i32 %st\n\
}}\n"
    );

    // 5. `@__zil_async_scope_step_pinned` & `@__zil_async_task_step`
    let _ = write!(
        out,
        "define {linkage}void @__zil_async_scope_step_pinned(ptr %scope, ptr %skip) {{\n\
entry:\n\
  %is_null = icmp eq ptr %scope, null\n\
  br i1 %is_null, label %done, label %start\n\
start:\n\
  %hd_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 0\n\
  %hd = load ptr, ptr %hd_p\n\
  br label %loop\n\
loop:\n\
  %cur = phi ptr [ %hd, %start ], [ %next, %advance ]\n\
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
  %__ig = call i32 @__zil_async_task_step_single(ptr %cur)\n\
  br label %advance\n\
advance:\n\
  br label %loop\n\
done:\n\
  ret void\n\
}}\n\
define {linkage}i32 @__zil_async_task_step(ptr %task) {{\n\
entry:\n\
  %st = call i32 @__zil_async_task_step_single(ptr %task)\n\
  %is_run = icmp eq i32 %st, 0\n\
  br i1 %is_run, label %step_siblings, label %done\n\
step_siblings:\n\
  %sc_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 14\n\
  %sc = load ptr, ptr %sc_p\n\
  call void @__zil_async_scope_step_pinned(ptr %sc, ptr %task)\n\
  ret i32 0\n\
done:\n\
  ret i32 %st\n\
}}\n"
    );

    // 6. `@__zil_async_task_cancel_req`, `@__zil_async_task_drop_handle`, `@__zil_async_task_drop_result`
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
  %__j_dh = call i32 @__zil_async_task_step_single(ptr %task)\n\
  call void @__zil_async_task_drop_result(ptr %task)\n\
  br label %done\n"
    } else {
        "  br label %done\n"
    };
    let _ = write!(
        out,
        "define {linkage}void @__zil_async_task_cancel_req(ptr %task) {{\n\
entry:\n\
  %is_null = icmp eq ptr %task, null\n\
  br i1 %is_null, label %done, label %set\n\
set:\n\
  %cf_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 1\n\
  store atomic i32 1, ptr %cf_p release, align 4\n\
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

    // 7. `@__zil_async_scope_cancel_all` & `@__zil_async_scope_poll_drain`
    let _ = write!(
        out,
        "define {linkage}void @__zil_async_scope_cancel_all(ptr %scope) {{\n\
entry:\n\
  %is_null = icmp eq ptr %scope, null\n\
  br i1 %is_null, label %done, label %start\n\
start:\n\
  %hd_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 0\n\
  %hd = load ptr, ptr %hd_p\n\
  br label %loop\n\
loop:\n\
  %cur = phi ptr [ %hd, %start ], [ %next, %step ]\n\
  %end = icmp eq ptr %cur, null\n\
  br i1 %end, label %done, label %step\n\
step:\n\
  call void @__zil_async_task_cancel_req(ptr %cur)\n\
  %nx_p = getelementptr inbounds %__zil_async_task, ptr %cur, i32 0, i32 13\n\
  %next = load ptr, ptr %nx_p\n\
  br label %loop\n\
done:\n\
  ret void\n\
}}\n\
define {linkage}i1 @__zil_async_scope_poll_drain(ptr %scope) {{\n\
entry:\n\
  %is_null = icmp eq ptr %scope, null\n\
  br i1 %is_null, label %ret_true, label %start\n\
start:\n\
  %hd_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 0\n\
  %hd = load ptr, ptr %hd_p\n\
  %empty = icmp eq ptr %hd, null\n\
  br i1 %empty, label %ret_true, label %step_loop\n\
step_loop:\n\
  %cur = phi ptr [ %hd, %start ], [ %next, %step_body ]\n\
  %any = phi i1 [ false, %start ], [ %any_next, %step_body ]\n\
  %end = icmp eq ptr %cur, null\n\
  br i1 %end, label %after_step, label %step_body\n\
step_body:\n\
  %st = call i32 @__zil_async_task_step_single(ptr %cur)\n\
  %run = icmp eq i32 %st, 0\n\
  %any_next = or i1 %any, %run\n\
  %nx_p = getelementptr inbounds %__zil_async_task, ptr %cur, i32 0, i32 13\n\
  %next = load ptr, ptr %nx_p\n\
  br label %step_loop\n\
after_step:\n\
  br i1 %any, label %ret_false, label %free_loop\n\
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

    // 8. Blocking OS thread offload helpers (`zil_async.md §9`):
    // Layout `%__zil_async_blocking = { i32 done, i32 joined, i64 os_thread, ptr env, ptr call_fn, ptr res_ptr, ptr res_drop_fn }`.
    let blk_spawn_ir = if is_windows {
        "  %h = call ptr @_beginthreadex(ptr null, i32 0, ptr @__zil_async_blocking_entry, ptr %b, i32 0, ptr null)\n\
  %tok = icmp ne ptr %h, null\n\
  br i1 %tok, label %save_tid, label %run_inline\n\
save_tid:\n\
  %hi = ptrtoint ptr %h to i64\n\
  %tid_p = getelementptr inbounds %__zil_async_blocking, ptr %b, i32 0, i32 2\n\
  store i64 %hi, ptr %tid_p\n\
  br label %done\n"
    } else {
        "  %tid_p = getelementptr inbounds %__zil_async_blocking, ptr %b, i32 0, i32 2\n\
  %rc = call i32 @pthread_create(ptr %tid_p, ptr null, ptr @__zil_async_blocking_entry, ptr %b)\n\
  %tok = icmp eq i32 %rc, 0\n\
  br i1 %tok, label %done, label %run_inline\n"
    };
    let blk_join_ir = if is_windows {
        "  %tid_p = getelementptr inbounds %__zil_async_blocking, ptr %b, i32 0, i32 2\n\
  %hi = load i64, ptr %tid_p\n\
  %h = inttoptr i64 %hi to ptr\n\
  %wrc = call i32 @WaitForSingleObject(ptr %h, i32 -1)\n\
  %crc = call i32 @CloseHandle(ptr %h)\n\
  store i32 1, ptr %jn_p\n\
  ret i1 true\n"
    } else {
        "  %tid_p = getelementptr inbounds %__zil_async_blocking, ptr %b, i32 0, i32 2\n\
  %tid = load i64, ptr %tid_p\n\
  %jrc = call i32 @pthread_join(i64 %tid, ptr null)\n\
  store i32 1, ptr %jn_p\n\
  ret i1 true\n"
    };
    let _ = write!(
        out,
        "define internal {worker_ret_ty} @__zil_async_blocking_entry(ptr %b) {{\n\
entry:\n\
  %dn_p = getelementptr inbounds %__zil_async_blocking, ptr %b, i32 0, i32 0\n\
  %ev_p = getelementptr inbounds %__zil_async_blocking, ptr %b, i32 0, i32 3\n\
  %cf_p = getelementptr inbounds %__zil_async_blocking, ptr %b, i32 0, i32 4\n\
  %rp_p = getelementptr inbounds %__zil_async_blocking, ptr %b, i32 0, i32 5\n\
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
  ret {worker_ret_val}\n\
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
{blk_spawn_ir}\
run_inline:\n\
  %jn_p = getelementptr inbounds %__zil_async_blocking, ptr %b, i32 0, i32 1\n\
  store i32 1, ptr %jn_p\n\
  %ig = call {worker_ret_ty} @__zil_async_blocking_entry(ptr %b)\n\
  br label %done\n\
done:\n\
  ret ptr %b\n\
}}\n\
define {linkage}i1 @__zil_async_blocking_poll(ptr %b) {{\n\
entry:\n\
  %dn_p = getelementptr inbounds %__zil_async_blocking, ptr %b, i32 0, i32 0\n\
  %dn = load atomic i32, ptr %dn_p acquire, align 4\n\
  %is_done = icmp ne i32 %dn, 0\n\
  br i1 %is_done, label %check_join, label %still_running\n\
still_running:\n\
  ret i1 false\n\
check_join:\n\
  %jn_p = getelementptr inbounds %__zil_async_blocking, ptr %b, i32 0, i32 1\n\
  %jn = load i32, ptr %jn_p\n\
  %already = icmp ne i32 %jn, 0\n\
  br i1 %already, label %ret_ok, label %do_join\n\
do_join:\n\
{blk_join_ir}\
ret_ok:\n\
  ret i1 true\n\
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

    // 9. Bounded task group & one-shot reservation helpers (`spec/async.md §4.5–§4.6, §10.2`).
    //    Emitted ONLY when `uses_bounded_async == true` so ordinary host builds pay zero cost.
    //    Layout `%__zil_async_group = { i64 cap, i64 avail, i64 reserved, i64 active, i64 pending }`.
    if uses_bounded_async {
        let _ = write!(
            out,
            "define {linkage}ptr @__zil_async_group_new(i64 %cap) {{\n\
entry:\n\
  %is_pos = icmp sgt i64 %cap, 0\n\
  %eff = select i1 %is_pos, i64 %cap, i64 0\n\
  %sz_p = getelementptr %__zil_async_group, ptr null, i32 1\n\
  %sz = ptrtoint ptr %sz_p to i64\n\
  %g = call ptr @calloc(i64 1, i64 %sz)\n\
  %oom = icmp eq ptr %g, null\n\
  br i1 %oom, label %fail, label %ok\n\
fail:\n\
  call void @abort()\n\
  unreachable\n\
ok:\n\
  %cap_p = getelementptr inbounds %__zil_async_group, ptr %g, i32 0, i32 0\n\
  %av_p = getelementptr inbounds %__zil_async_group, ptr %g, i32 0, i32 1\n\
  store i64 %eff, ptr %cap_p\n\
  store atomic i64 %eff, ptr %av_p release, align 8\n\
  ret ptr %g\n\
}}\n\
define {linkage}void @__zil_async_group_drop(ptr %g) {{\n\
entry:\n\
  %is_null = icmp eq ptr %g, null\n\
  br i1 %is_null, label %done, label %do_free\n\
do_free:\n\
  call void @free(ptr %g)\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n\
define {linkage}i64 @__zil_async_group_capacity(ptr %g) {{\n\
entry:\n\
  %is_null = icmp eq ptr %g, null\n\
  br i1 %is_null, label %zero, label %load_cap\n\
zero:\n\
  ret i64 0\n\
load_cap:\n\
  %cap_p = getelementptr inbounds %__zil_async_group, ptr %g, i32 0, i32 0\n\
  %cap = load i64, ptr %cap_p\n\
  ret i64 %cap\n\
}}\n\
define {linkage}i64 @__zil_async_group_available(ptr %g) {{\n\
entry:\n\
  %is_null = icmp eq ptr %g, null\n\
  br i1 %is_null, label %zero, label %load_av\n\
zero:\n\
  ret i64 0\n\
load_av:\n\
  %av_p = getelementptr inbounds %__zil_async_group, ptr %g, i32 0, i32 1\n\
  %av = load atomic i64, ptr %av_p acquire, align 8\n\
  ret i64 %av\n\
}}\n\
define {linkage}ptr @__zil_async_group_try_reserve(ptr %g) {{\n\
entry:\n\
  %is_null = icmp eq ptr %g, null\n\
  br i1 %is_null, label %host_unbounded, label %try_loop\n\
host_unbounded:\n\
  %sent = inttoptr i64 1 to ptr\n\
  ret ptr %sent\n\
try_loop:\n\
  %av_p = getelementptr inbounds %__zil_async_group, ptr %g, i32 0, i32 1\n\
  %cur = load atomic i64, ptr %av_p acquire, align 8\n\
  %empty = icmp sle i64 %cur, 0\n\
  br i1 %empty, label %full, label %cas\n\
cas:\n\
  %next = sub i64 %cur, 1\n\
  %res = cmpxchg ptr %av_p, i64 %cur, i64 %next acq_rel acquire\n\
  %ok = extractvalue {{ i64, i1 }} %res, 1\n\
  br i1 %ok, label %acquired, label %try_loop\n\
acquired:\n\
  %rs_p = getelementptr inbounds %__zil_async_group, ptr %g, i32 0, i32 2\n\
  %__r1 = atomicrmw add ptr %rs_p, i64 1 release, align 8\n\
  ret ptr %g\n\
full:\n\
  ret ptr null\n\
}}\n\
define {linkage}void @__zil_async_reservation_drop(ptr %res) {{\n\
entry:\n\
  %ri = ptrtoint ptr %res to i64\n\
  %skip = icmp ule i64 %ri, 1\n\
  br i1 %skip, label %done, label %release_slot\n\
release_slot:\n\
  %rs_p = getelementptr inbounds %__zil_async_group, ptr %res, i32 0, i32 2\n\
  %av_p = getelementptr inbounds %__zil_async_group, ptr %res, i32 0, i32 1\n\
  %__r1 = atomicrmw sub ptr %rs_p, i64 1 acq_rel, align 8\n\
  %__r2 = atomicrmw add ptr %av_p, i64 1 release, align 8\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n\
define internal void @__zil_async_task_mark_pending(ptr %task) {{\n\
entry:\n\
  %grp_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 15\n\
  %grp = load ptr, ptr %grp_p\n\
  %is_null = icmp eq ptr %grp, null\n\
  br i1 %is_null, label %done, label %shift\n\
shift:\n\
  %ac_p = getelementptr inbounds %__zil_async_group, ptr %grp, i32 0, i32 3\n\
  %pd_p = getelementptr inbounds %__zil_async_group, ptr %grp, i32 0, i32 4\n\
  %__a = atomicrmw sub ptr %ac_p, i64 1 acq_rel, align 8\n\
  %__p = atomicrmw add ptr %pd_p, i64 1 release, align 8\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n\
define {linkage}void @__zil_async_task_release_group(ptr %task) {{\n\
entry:\n\
  %is_null = icmp eq ptr %task, null\n\
  br i1 %is_null, label %done, label %load_g\n\
load_g:\n\
  %grp_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 15\n\
  %grp = load ptr, ptr %grp_p\n\
  %no_g = icmp eq ptr %grp, null\n\
  br i1 %no_g, label %done, label %once\n\
once:\n\
  %rel_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 16\n\
  %cas = cmpxchg ptr %rel_p, i32 0, i32 1 acq_rel acquire\n\
  %won = extractvalue {{ i32, i1 }} %cas, 1\n\
  br i1 %won, label %ret_slot, label %done\n\
ret_slot:\n\
  %pd_p = getelementptr inbounds %__zil_async_group, ptr %grp, i32 0, i32 4\n\
  %av_p = getelementptr inbounds %__zil_async_group, ptr %grp, i32 0, i32 1\n\
  %__p = atomicrmw sub ptr %pd_p, i64 1 acq_rel, align 8\n\
  %__a = atomicrmw add ptr %av_p, i64 1 release, align 8\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n\
define {linkage}ptr @__zil_async_task_spawn_reserved(ptr %scope, ptr %res, i32 %pinned, ptr %frame, ptr %poll_fn, ptr %drop_fn, ptr %res_ptr, ptr %res_drop_fn) {{\n\
entry:\n\
  %ri = ptrtoint ptr %res to i64\n\
  %is_grp = icmp ugt i64 %ri, 1\n\
  br i1 %is_grp, label %bounded, label %unbounded\n\
bounded:\n\
  %rs_p = getelementptr inbounds %__zil_async_group, ptr %res, i32 0, i32 2\n\
  %ac_p = getelementptr inbounds %__zil_async_group, ptr %res, i32 0, i32 3\n\
  %__r = atomicrmw sub ptr %rs_p, i64 1 acq_rel, align 8\n\
  %__a = atomicrmw add ptr %ac_p, i64 1 release, align 8\n\
  %tb = call ptr @__zil_async_task_spawn_impl(ptr %scope, ptr %res, i32 %pinned, ptr %frame, ptr %poll_fn, ptr %drop_fn, ptr %res_ptr, ptr %res_drop_fn)\n\
  ret ptr %tb\n\
unbounded:\n\
  %tu = call ptr @__zil_async_task_spawn_impl(ptr %scope, ptr null, i32 %pinned, ptr %frame, ptr %poll_fn, ptr %drop_fn, ptr %res_ptr, ptr %res_drop_fn)\n\
  ret ptr %tu\n\
}}\n"
        );
    }
}
