//! Lightweight Waker atomic state machine (`IDLE=0`, `RUNNING=1`, `NOTIFIED=2`,
//! `DONE=3`), thread-local active waker slot, cooperative `yield_cur`, and
//! root `block_on` driver (zero busy-waiting).
//!
//! `%__zil_waker = type { i32 sched_state, i32 kind, ptr target, ptr owner, ptr q_next, ptr scope }`
//! - `kind == 0`: movable pool task (`target = %__zil_async_task*`)
//! - `kind == 1`: pinned owner-thread task (`target = %__zil_async_task*`, `owner = parent %__zil_waker*`)
//! - `kind == 2`: root `main` waiter (`target = %__zil_root_sync* = { [8 x i64] mu, [8 x i64] cv }`)

use std::fmt::Write as _;

pub(super) fn emit_defs(out: &mut String, linkage: &str) {
    let _ = write!(
        out,
        "\n@__zil_tls_cur_waker = internal thread_local global ptr null\n\
define internal ptr @__zil_async_cur_waker() {{\n\
entry:\n\
  %w = load ptr, ptr @__zil_tls_cur_waker\n\
  ret ptr %w\n\
}}\n\
define internal void @__zil_async_waker_wake(ptr %w) {{\n\
entry:\n\
  %is_null = icmp eq ptr %w, null\n\
  br i1 %is_null, label %done, label %cas_loop\n\
cas_loop:\n\
  %st_p = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 0\n\
  %cur = load atomic i32, ptr %st_p acquire, align 4\n\
  %is_idle = icmp eq i32 %cur, 0\n\
  br i1 %is_idle, label %try_idle, label %check_run\n\
try_idle:\n\
  %r0 = cmpxchg ptr %st_p, i32 0, i32 2 acq_rel acquire\n\
  %ok0 = extractvalue {{ i32, i1 }} %r0, 1\n\
  br i1 %ok0, label %dispatch, label %cas_loop\n\
check_run:\n\
  %is_run = icmp eq i32 %cur, 1\n\
  br i1 %is_run, label %try_run, label %done\n\
try_run:\n\
  %r1 = cmpxchg ptr %st_p, i32 1, i32 2 acq_rel acquire\n\
  %ok1 = extractvalue {{ i32, i1 }} %r1, 1\n\
  br i1 %ok1, label %done, label %cas_loop\n\
dispatch:\n\
  %kp = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 1\n\
  %kind = load i32, ptr %kp\n\
  %is_pool = icmp eq i32 %kind, 0\n\
  br i1 %is_pool, label %wake_pool, label %check_pin\n\
wake_pool:\n\
  call void @__zil_async_pool_enqueue(ptr %w)\n\
  ret void\n\
check_pin:\n\
  %is_pin = icmp eq i32 %kind, 1\n\
  br i1 %is_pin, label %wake_pin, label %wake_root\n\
wake_pin:\n\
  %scp = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 5\n\
  %sc = load ptr, ptr %scp\n\
  %has_sc = icmp ne ptr %sc, null\n\
  br i1 %has_sc, label %bump_sc, label %wake_owner\n\
bump_sc:\n\
  %ep_p = getelementptr inbounds %__zil_async_scope, ptr %sc, i32 0, i32 1\n\
  %__ep = atomicrmw add ptr %ep_p, i32 1 acq_rel, align 4\n\
  call void @__zil_async_wake_addr(ptr %ep_p, i1 true)\n\
  br label %wake_owner\n\
wake_owner:\n\
  %owp = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 3\n\
  %ow = load ptr, ptr %owp\n\
  call void @__zil_async_waker_wake(ptr %ow)\n\
  ret void\n\
wake_root:\n\
  %tp = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 2\n\
  %rs = load ptr, ptr %tp\n\
  %mu_p = getelementptr inbounds {{ [8 x i64], [8 x i64] }}, ptr %rs, i32 0, i32 0\n\
  %cv_p = getelementptr inbounds {{ [8 x i64], [8 x i64] }}, ptr %rs, i32 0, i32 1\n\
  call void @__zil_os_mu_lock(ptr %mu_p)\n\
  call void @__zil_os_cv_signal(ptr %cv_p)\n\
  call void @__zil_os_mu_unlock(ptr %mu_p)\n\
  ret void\n\
done:\n\
  ret void\n\
}}\n\
define {linkage}void @__zil_async_yield_cur() {{\n\
entry:\n\
  %w = load ptr, ptr @__zil_tls_cur_waker\n\
  call void @__zil_async_waker_wake(ptr %w)\n\
  ret void\n\
}}\n\
define {linkage}i32 @__zil_async_block_on(ptr %frame, ptr %poll_fn, ptr %out_ret) {{\n\
entry:\n\
  %rs = alloca {{ [8 x i64], [8 x i64] }}\n\
  store {{ [8 x i64], [8 x i64] }} zeroinitializer, ptr %rs\n\
  %mu_p = getelementptr inbounds {{ [8 x i64], [8 x i64] }}, ptr %rs, i32 0, i32 0\n\
  %cv_p = getelementptr inbounds {{ [8 x i64], [8 x i64] }}, ptr %rs, i32 0, i32 1\n\
  call void @__zil_os_mu_init(ptr %mu_p)\n\
  call void @__zil_os_cv_init(ptr %cv_p)\n\
  %w = alloca %__zil_waker\n\
  store %__zil_waker zeroinitializer, ptr %w\n\
  %st_p = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 0\n\
  %kp = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 1\n\
  %tp = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 2\n\
  store i32 1, ptr %st_p\n\
  store i32 2, ptr %kp\n\
  store ptr %rs, ptr %tp\n\
  %cancel = alloca i32\n\
  store i32 0, ptr %cancel\n\
  %prev_w = load ptr, ptr @__zil_tls_cur_waker\n\
  store ptr %w, ptr @__zil_tls_cur_waker\n\
  br label %poll_loop\n\
poll_loop:\n\
  %__sprev = atomicrmw xchg ptr %st_p, i32 1 seq_cst, align 4\n\
  %pst = call i32 %poll_fn(ptr %frame, ptr %out_ret, ptr %cancel)\n\
  %is_pend = icmp eq i32 %pst, 1\n\
  br i1 %is_pend, label %try_park, label %finish\n\
try_park:\n\
  %cas = cmpxchg ptr %st_p, i32 1, i32 0 acq_rel acquire\n\
  %parked = extractvalue {{ i32, i1 }} %cas, 1\n\
  br i1 %parked, label %sleep_enter, label %poll_loop\n\
sleep_enter:\n\
  call void @__zil_os_mu_lock(ptr %mu_p)\n\
  br label %sleep_check\n\
sleep_check:\n\
  %s_now = load atomic i32, ptr %st_p acquire, align 4\n\
  %still_idle = icmp eq i32 %s_now, 0\n\
  br i1 %still_idle, label %do_wait, label %sleep_exit\n\
do_wait:\n\
  call void @__zil_os_cv_wait(ptr %cv_p, ptr %mu_p)\n\
  br label %sleep_check\n\
sleep_exit:\n\
  call void @__zil_os_mu_unlock(ptr %mu_p)\n\
  br label %poll_loop\n\
finish:\n\
  store atomic i32 3, ptr %st_p release, align 4\n\
  store ptr %prev_w, ptr @__zil_tls_cur_waker\n\
  ret i32 %pst\n\
}}\n"
    );
}
