//! First-class serial scope executor runtime (`spec/async.md §13`, ZIL-0.10).
//!
//! `%__zil_serial_exec = type { [8 x i64] mu, ptr q_head, ptr q_tail, i32 token, i32 parent_wants_turn, ptr parent_waker, i32 parent_has_token }`
//!
//! Guarantees strict single-executor mutual exclusion (with full acquire-release
//! happens-before across every segment handoff) for `serial @w { ... }` and all
//! `go` tasks spawned inside it (`waker.kind == 3`, `waker.owner = exec`), with
//! zero recursive re-entrant pumping and zero parent/child starvation.

use std::fmt::Write as _;

pub(super) fn emit_decls(out: &mut String) {
    out.push_str("declare ptr @__zil_serial_exec_cur()\n");
    out.push_str("declare ptr @__zil_serial_exec_new()\n");
    out.push_str("declare ptr @__zil_serial_exec_enter(ptr)\n");
    out.push_str("declare void @__zil_serial_exec_exit(ptr, ptr)\n");
    out.push_str("declare i1 @__zil_serial_exec_try_acquire_parent(ptr)\n");
    out.push_str("declare void @__zil_serial_exec_suspend_release(ptr, ptr)\n");
    out.push_str("declare void @__zil_serial_exec_destroy(ptr)\n");
}

pub(super) fn emit_defs(out: &mut String, linkage: &str, no_heap: bool) {
    let new_body = if no_heap {
        "entry:\n\
  call void @abort()\n\
  unreachable\n"
    } else {
        "entry:\n\
  %sz_p = getelementptr %__zil_serial_exec, ptr null, i32 1\n\
  %sz = ptrtoint ptr %sz_p to i64\n\
  %exec = call ptr @calloc(i64 1, i64 %sz)\n\
  %oom = icmp eq ptr %exec, null\n\
  br i1 %oom, label %fail_oom, label %init\n\
fail_oom:\n\
  call void @abort()\n\
  unreachable\n\
init:\n\
  %mu_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 0\n\
  call void @__zil_os_mu_init(ptr %mu_p)\n\
  ret ptr %exec\n"
    };
    let destroy_body = if no_heap {
        "entry:\n\
  ret void\n"
    } else {
        "entry:\n\
  %is_null = icmp eq ptr %exec, null\n\
  br i1 %is_null, label %done, label %do_free\n\
do_free:\n\
  %mu_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 0\n\
  call void @__zil_os_mu_destroy(ptr %mu_p)\n\
  call void @free(ptr %exec)\n\
  br label %done\n\
done:\n\
  ret void\n"
    };
    let _ = write!(
        out,
        "\n@__zil_tls_cur_serial_exec = internal thread_local global ptr null\n\
define {linkage}ptr @__zil_serial_exec_cur() {{\n\
entry:\n\
  %cur = load ptr, ptr @__zil_tls_cur_serial_exec\n\
  ret ptr %cur\n\
}}\n\
define internal ptr @__zil_serial_exec_set_tls(ptr %next) {{\n\
entry:\n\
  %prev = load ptr, ptr @__zil_tls_cur_serial_exec\n\
  store ptr %next, ptr @__zil_tls_cur_serial_exec\n\
  ret ptr %prev\n\
}}\n\
define {linkage}ptr @__zil_serial_exec_new() {{\n\
{new_body}}}\n\
define {linkage}ptr @__zil_serial_exec_enter(ptr %exec) {{\n\
entry:\n\
  %mu_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 0\n\
  call void @__zil_os_mu_lock(ptr %mu_p)\n\
  %tok_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 3\n\
  store i32 1, ptr %tok_p\n\
  call void @__zil_os_mu_unlock(ptr %mu_p)\n\
  %prev = load ptr, ptr @__zil_tls_cur_serial_exec\n\
  store ptr %exec, ptr @__zil_tls_cur_serial_exec\n\
  ret ptr %prev\n\
}}\n\
define {linkage}void @__zil_serial_exec_exit(ptr %exec, ptr %prev) {{\n\
entry:\n\
  store ptr %prev, ptr @__zil_tls_cur_serial_exec\n\
  %mu_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 0\n\
  call void @__zil_os_mu_lock(ptr %mu_p)\n\
  %tok_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 3\n\
  store i32 0, ptr %tok_p\n\
  call void @__zil_os_mu_unlock(ptr %mu_p)\n\
  ret void\n\
}}\n\
define {linkage}i1 @__zil_serial_exec_try_acquire_parent(ptr %exec) {{\n\
entry:\n\
  %mu_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 0\n\
  call void @__zil_os_mu_lock(ptr %mu_p)\n\
  %pht_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 6\n\
  %pht = load i32, ptr %pht_p\n\
  %has_pht = icmp ne i32 %pht, 0\n\
  br i1 %has_pht, label %take_handoff, label %chk_free\n\
take_handoff:\n\
  store i32 0, ptr %pht_p\n\
  call void @__zil_os_mu_unlock(ptr %mu_p)\n\
  store ptr %exec, ptr @__zil_tls_cur_serial_exec\n\
  ret i1 true\n\
chk_free:\n\
  %tok_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 3\n\
  %tok = load i32, ptr %tok_p\n\
  %is_free = icmp eq i32 %tok, 0\n\
  br i1 %is_free, label %take_free, label %wait_turn\n\
take_free:\n\
  store i32 1, ptr %tok_p\n\
  call void @__zil_os_mu_unlock(ptr %mu_p)\n\
  store ptr %exec, ptr @__zil_tls_cur_serial_exec\n\
  ret i1 true\n\
wait_turn:\n\
  %pw = call ptr @__zil_async_cur_waker()\n\
  %pwt_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 4\n\
  %pw_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 5\n\
  store i32 1, ptr %pwt_p\n\
  store ptr %pw, ptr %pw_p\n\
  call void @__zil_os_mu_unlock(ptr %mu_p)\n\
  ret i1 false\n\
}}\n\
define {linkage}void @__zil_serial_exec_suspend_release(ptr %exec, ptr %prev) {{\n\
entry:\n\
  store ptr %prev, ptr @__zil_tls_cur_serial_exec\n\
  %mu_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 0\n\
  call void @__zil_os_mu_lock(ptr %mu_p)\n\
  %qh_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 1\n\
  %hd = load ptr, ptr %qh_p\n\
  %has_q = icmp ne ptr %hd, null\n\
  br i1 %has_q, label %pop_child, label %set_free\n\
pop_child:\n\
  %nx_p = getelementptr inbounds %__zil_waker, ptr %hd, i32 0, i32 4\n\
  %nx = load ptr, ptr %nx_p\n\
  store ptr null, ptr %nx_p\n\
  store ptr %nx, ptr %qh_p\n\
  %now_empty = icmp eq ptr %nx, null\n\
  br i1 %now_empty, label %clear_tail, label %unlock_and_dispatch\n\
clear_tail:\n\
  %qt_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 2\n\
  store ptr null, ptr %qt_p\n\
  br label %unlock_and_dispatch\n\
unlock_and_dispatch:\n\
  call void @__zil_os_mu_unlock(ptr %mu_p)\n\
  call void @__zil_async_pool_enqueue_global(ptr %hd)\n\
  ret void\n\
set_free:\n\
  %tok_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 3\n\
  store i32 0, ptr %tok_p\n\
  call void @__zil_os_mu_unlock(ptr %mu_p)\n\
  ret void\n\
}}\n\
define internal void @__zil_serial_exec_enqueue(ptr %exec, ptr %w) {{\n\
entry:\n\
  %mu_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 0\n\
  call void @__zil_os_mu_lock(ptr %mu_p)\n\
  %wnx_p = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 4\n\
  store ptr null, ptr %wnx_p\n\
  %tok_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 3\n\
  %tok = load i32, ptr %tok_p\n\
  %is_free = icmp eq i32 %tok, 0\n\
  br i1 %is_free, label %dispatch_now, label %push_tail\n\
dispatch_now:\n\
  store i32 1, ptr %tok_p\n\
  call void @__zil_os_mu_unlock(ptr %mu_p)\n\
  call void @__zil_async_pool_enqueue_global(ptr %w)\n\
  ret void\n\
push_tail:\n\
  %qh_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 1\n\
  %qt_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 2\n\
  %tl = load ptr, ptr %qt_p\n\
  %is_empty = icmp eq ptr %tl, null\n\
  br i1 %is_empty, label %push_first, label %push_link\n\
push_first:\n\
  store ptr %w, ptr %qh_p\n\
  store ptr %w, ptr %qt_p\n\
  call void @__zil_os_mu_unlock(ptr %mu_p)\n\
  ret void\n\
push_link:\n\
  %tnx_p = getelementptr inbounds %__zil_waker, ptr %tl, i32 0, i32 4\n\
  store ptr %w, ptr %tnx_p\n\
  store ptr %w, ptr %qt_p\n\
  call void @__zil_os_mu_unlock(ptr %mu_p)\n\
  ret void\n\
}}\n\
define internal void @__zil_serial_exec_yield(ptr %exec, ptr %w) {{\n\
entry:\n\
  %mu_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 0\n\
  call void @__zil_os_mu_lock(ptr %mu_p)\n\
  %pwt_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 4\n\
  %pwt = load i32, ptr %pwt_p\n\
  %want_p = icmp ne i32 %pwt, 0\n\
  br i1 %want_p, label %push_and_wake_parent, label %chk_empty\n\
chk_empty:\n\
  %qh_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 1\n\
  %hd = load ptr, ptr %qh_p\n\
  %is_sole = icmp eq ptr %hd, null\n\
  br i1 %is_sole, label %fast_self, label %rotate_fifo\n\
fast_self:\n\
  call void @__zil_os_mu_unlock(ptr %mu_p)\n\
  call void @__zil_async_pool_enqueue_requeue(ptr %w)\n\
  ret void\n\
rotate_fifo:\n\
  %wnx_p = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 4\n\
  store ptr null, ptr %wnx_p\n\
  %qt_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 2\n\
  %tl = load ptr, ptr %qt_p\n\
  %tnx_p = getelementptr inbounds %__zil_waker, ptr %tl, i32 0, i32 4\n\
  store ptr %w, ptr %tnx_p\n\
  store ptr %w, ptr %qt_p\n\
  %nx_p = getelementptr inbounds %__zil_waker, ptr %hd, i32 0, i32 4\n\
  %nx = load ptr, ptr %nx_p\n\
  store ptr null, ptr %nx_p\n\
  store ptr %nx, ptr %qh_p\n\
  call void @__zil_os_mu_unlock(ptr %mu_p)\n\
  call void @__zil_async_pool_enqueue_requeue(ptr %hd)\n\
  ret void\n\
push_and_wake_parent:\n\
  %pwnx_p = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 4\n\
  store ptr null, ptr %pwnx_p\n\
  %pqh_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 1\n\
  %pqt_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 2\n\
  %ptl = load ptr, ptr %pqt_p\n\
  %pis_empty = icmp eq ptr %ptl, null\n\
  br i1 %pis_empty, label %ppush_first, label %ppush_link\n\
ppush_first:\n\
  store ptr %w, ptr %pqh_p\n\
  store ptr %w, ptr %pqt_p\n\
  br label %wake_parent\n\
ppush_link:\n\
  %ptnx_p = getelementptr inbounds %__zil_waker, ptr %ptl, i32 0, i32 4\n\
  store ptr %w, ptr %ptnx_p\n\
  store ptr %w, ptr %pqt_p\n\
  br label %wake_parent\n\
wake_parent:\n\
  store i32 0, ptr %pwt_p\n\
  %pht_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 6\n\
  store i32 1, ptr %pht_p\n\
  %pw_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 5\n\
  %pw = load ptr, ptr %pw_p\n\
  store ptr null, ptr %pw_p\n\
  call void @__zil_async_waker_wake(ptr %pw)\n\
  call void @__zil_os_mu_unlock(ptr %mu_p)\n\
  ret void\n\
}}\n\
define internal void @__zil_serial_exec_release(ptr %exec) {{\n\
entry:\n\
  %mu_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 0\n\
  call void @__zil_os_mu_lock(ptr %mu_p)\n\
  %pwt_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 4\n\
  %pwt = load i32, ptr %pwt_p\n\
  %want_p = icmp ne i32 %pwt, 0\n\
  br i1 %want_p, label %wake_parent, label %chk_q\n\
wake_parent:\n\
  store i32 0, ptr %pwt_p\n\
  %pht_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 6\n\
  store i32 1, ptr %pht_p\n\
  %pw_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 5\n\
  %pw = load ptr, ptr %pw_p\n\
  store ptr null, ptr %pw_p\n\
  call void @__zil_async_waker_wake(ptr %pw)\n\
  call void @__zil_os_mu_unlock(ptr %mu_p)\n\
  ret void\n\
chk_q:\n\
  %qh_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 1\n\
  %hd = load ptr, ptr %qh_p\n\
  %has_q = icmp ne ptr %hd, null\n\
  br i1 %has_q, label %pop_next, label %set_free\n\
pop_next:\n\
  %nx_p = getelementptr inbounds %__zil_waker, ptr %hd, i32 0, i32 4\n\
  %nx = load ptr, ptr %nx_p\n\
  store ptr null, ptr %nx_p\n\
  store ptr %nx, ptr %qh_p\n\
  %now_empty = icmp eq ptr %nx, null\n\
  br i1 %now_empty, label %clear_tail, label %unlock_and_dispatch\n\
clear_tail:\n\
  %qt_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 2\n\
  store ptr null, ptr %qt_p\n\
  br label %unlock_and_dispatch\n\
unlock_and_dispatch:\n\
  call void @__zil_os_mu_unlock(ptr %mu_p)\n\
  call void @__zil_async_pool_enqueue_requeue(ptr %hd)\n\
  ret void\n\
set_free:\n\
  %tok_p = getelementptr inbounds %__zil_serial_exec, ptr %exec, i32 0, i32 3\n\
  store i32 0, ptr %tok_p\n\
  call void @__zil_os_mu_unlock(ptr %mu_p)\n\
  ret void\n\
}}\n\
define {linkage}void @__zil_serial_exec_destroy(ptr %exec) {{\n\
{destroy_body}}}\n"
    );
}
