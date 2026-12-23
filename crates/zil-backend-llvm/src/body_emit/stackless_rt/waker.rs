//! Lightweight Waker atomic state machine (`IDLE=0`, `RUNNING=1`, `NOTIFIED=2`,
//! `DONE=3`), thread-local active waker slot, cooperative `yield_cur`, and
//! root `block_on` driver (brief bounded spin before zero-CPU condvar sleep).
//!
//! `%__zil_waker = type { i32 sched_state, i32 kind, ptr target, ptr owner, ptr q_next, ptr scope, i32 in_flight }`
//! - `kind == 0`: movable pool task (`target = %__zil_async_task*`)
//! - `kind == 1`: pinned owner-thread task (`target = %__zil_async_task*`, `owner = parent %__zil_waker*`)
//! - `kind == 2`: root `main` waiter (`target = { [8 x i64] mu, [8 x i64] cv, i32 sleeping }*`)

use std::fmt::Write as _;

pub(super) fn emit_defs(out: &mut String, linkage: &str, no_heap: bool) {
    if no_heap {
        let _ = write!(
            out,
            "\n@__zil_tls_cur_waker = internal thread_local global ptr null\n\
define {linkage}ptr @__zil_async_frame_alloc(i64 %sz) {{\n\
entry:\n\
  call void @abort()\n\
  unreachable\n\
}}\n\
define {linkage}void @__zil_async_frame_free(ptr %p, i64 %sz) {{\n\
entry:\n\
  ret void\n\
}}\n\
define internal ptr @__zil_async_cur_waker() {{\n\
entry:\n\
  %w = load ptr, ptr @__zil_tls_cur_waker\n\
  ret ptr %w\n\
}}\n"
        );
    } else {
        let _ = write!(
            out,
            "\n@__zil_tls_cur_waker = internal thread_local global ptr null\n\
@__zil_tls_fc_ptrs = internal thread_local global [32 x ptr] zeroinitializer\n\
@__zil_tls_fc_caps = internal thread_local global [32 x i64] zeroinitializer\n\
@__zil_tls_fc_len = internal thread_local global i32 0\n\
define {linkage}ptr @__zil_async_frame_alloc(i64 %sz) {{\n\
entry:\n\
  %n = load i32, ptr @__zil_tls_fc_len\n\
  %has = icmp sgt i32 %n, 0\n\
  br i1 %has, label %scan_init, label %do_calloc\n\
scan_init:\n\
  %max_cap = shl i64 %sz, 2\n\
  %nm1 = sub i32 %n, 1\n\
  br label %scan\n\
scan:\n\
  %idx = phi i32 [ %nm1, %scan_init ], [ %idx_prev, %scan_next ]\n\
  %idx64 = sext i32 %idx to i64\n\
  %cp = getelementptr inbounds [32 x i64], ptr @__zil_tls_fc_caps, i64 0, i64 %idx64\n\
  %cap = load i64, ptr %cp\n\
  %ge = icmp uge i64 %cap, %sz\n\
  %le = icmp ule i64 %cap, %max_cap\n\
  %fit = and i1 %ge, %le\n\
  br i1 %fit, label %hit, label %scan_next\n\
scan_next:\n\
  %more = icmp sgt i32 %idx, 0\n\
  %idx_prev = sub i32 %idx, 1\n\
  br i1 %more, label %scan, label %do_calloc\n\
hit:\n\
  %pp = getelementptr inbounds [32 x ptr], ptr @__zil_tls_fc_ptrs, i64 0, i64 %idx64\n\
  %p = load ptr, ptr %pp\n\
  %last64 = sext i32 %nm1 to i64\n\
  %lpp = getelementptr inbounds [32 x ptr], ptr @__zil_tls_fc_ptrs, i64 0, i64 %last64\n\
  %lcp = getelementptr inbounds [32 x i64], ptr @__zil_tls_fc_caps, i64 0, i64 %last64\n\
  %lp = load ptr, ptr %lpp\n\
  %lc = load i64, ptr %lcp\n\
  store ptr %lp, ptr %pp\n\
  store i64 %lc, ptr %cp\n\
  store i32 %nm1, ptr @__zil_tls_fc_len\n\
  %words = lshr i64 %sz, 3\n\
  br label %zword\n\
zword:\n\
  %wi = phi i64 [ 0, %hit ], [ %wi1, %zword_body ]\n\
  %wmore = icmp ult i64 %wi, %words\n\
  br i1 %wmore, label %zword_body, label %ztail_init\n\
zword_body:\n\
  %wslot = getelementptr inbounds i64, ptr %p, i64 %wi\n\
  store i64 0, ptr %wslot\n\
  %wi1 = add i64 %wi, 1\n\
  br label %zword\n\
ztail_init:\n\
  %woff = shl i64 %words, 3\n\
  br label %zbyte\n\
zbyte:\n\
  %bi = phi i64 [ %woff, %ztail_init ], [ %bi1, %zbyte_body ]\n\
  %bmore = icmp ult i64 %bi, %sz\n\
  br i1 %bmore, label %zbyte_body, label %ret_hit\n\
zbyte_body:\n\
  %bslot = getelementptr inbounds i8, ptr %p, i64 %bi\n\
  store i8 0, ptr %bslot\n\
  %bi1 = add i64 %bi, 1\n\
  br label %zbyte\n\
ret_hit:\n\
  ret ptr %p\n\
do_calloc:\n\
  %np = call ptr @calloc(i64 1, i64 %sz)\n\
  %oom = icmp eq ptr %np, null\n\
  br i1 %oom, label %fail_oom, label %ret_new\n\
fail_oom:\n\
  call void @abort()\n\
  unreachable\n\
ret_new:\n\
  ret ptr %np\n\
}}\n\
define {linkage}void @__zil_async_frame_free(ptr %p, i64 %sz) {{\n\
entry:\n\
  %is_null = icmp eq ptr %p, null\n\
  br i1 %is_null, label %done, label %chk_cache\n\
chk_cache:\n\
  %n = load i32, ptr @__zil_tls_fc_len\n\
  %room = icmp slt i32 %n, 32\n\
  %small = icmp ule i64 %sz, 8192\n\
  %keep = and i1 %room, %small\n\
  br i1 %keep, label %push_cache, label %do_free\n\
push_cache:\n\
  %n64 = sext i32 %n to i64\n\
  %pp = getelementptr inbounds [32 x ptr], ptr @__zil_tls_fc_ptrs, i64 0, i64 %n64\n\
  %cp = getelementptr inbounds [32 x i64], ptr @__zil_tls_fc_caps, i64 0, i64 %n64\n\
  store ptr %p, ptr %pp\n\
  store i64 %sz, ptr %cp\n\
  %n1 = add i32 %n, 1\n\
  store i32 %n1, ptr @__zil_tls_fc_len\n\
  ret void\n\
do_free:\n\
  call void @free(ptr %p)\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n\
define internal ptr @__zil_async_cur_waker() {{\n\
entry:\n\
  %w = load ptr, ptr @__zil_tls_cur_waker\n\
  ret ptr %w\n\
}}\n"
        );
    }
    let _ = write!(
        out,
        "declare void @llvm.x86.sse2.pause()\n\
define internal void @__zil_async_waker_pin(ptr %w) {{\n\
entry:\n\
  %is_null = icmp eq ptr %w, null\n\
  br i1 %is_null, label %done, label %do_pin\n\
do_pin:\n\
  %if_p = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 6\n\
  %__p = atomicrmw add ptr %if_p, i32 1 seq_cst, align 4\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n\
define internal void @__zil_async_waker_unpin(ptr %w) {{\n\
entry:\n\
  %is_null = icmp eq ptr %w, null\n\
  br i1 %is_null, label %done, label %do_unpin\n\
do_unpin:\n\
  %if_p = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 6\n\
  %__u = atomicrmw sub ptr %if_p, i32 1 acq_rel, align 4\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n\
define internal void @__zil_async_waker_wait_quiesce(ptr %w) {{\n\
entry:\n\
  %if_p = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 6\n\
  %c0 = load atomic i32, ptr %if_p acquire, align 4\n\
  %ok0 = icmp eq i32 %c0, 0\n\
  br i1 %ok0, label %done, label %spin\n\
spin:\n\
  call void @llvm.x86.sse2.pause()\n\
  %c = load atomic i32, ptr %if_p acquire, align 4\n\
  %ok = icmp eq i32 %c, 0\n\
  br i1 %ok, label %done, label %spin\n\
done:\n\
  ret void\n\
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
  %r0 = cmpxchg ptr %st_p, i32 0, i32 2 seq_cst acquire\n\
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
  br i1 %is_pin, label %wake_pin, label %check_serial\n\
check_serial:\n\
  %is_ser = icmp eq i32 %kind, 3\n\
  br i1 %is_ser, label %wake_serial, label %wake_root\n\
wake_serial:\n\
  %sowp = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 3\n\
  %sexec = load ptr, ptr %sowp\n\
  call void @__zil_serial_exec_enqueue(ptr %sexec, ptr %w)\n\
  ret void\n\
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
  %slp_p = getelementptr inbounds {{ [8 x i64], [8 x i64], i32 }}, ptr %rs, i32 0, i32 2\n\
  %slp = load atomic i32, ptr %slp_p seq_cst, align 4\n\
  %need_sig = icmp ne i32 %slp, 0\n\
  br i1 %need_sig, label %wake_root_cv, label %done\n\
wake_root_cv:\n\
  %mu_p = getelementptr inbounds {{ [8 x i64], [8 x i64], i32 }}, ptr %rs, i32 0, i32 0\n\
  %cv_p = getelementptr inbounds {{ [8 x i64], [8 x i64], i32 }}, ptr %rs, i32 0, i32 1\n\
  call void @__zil_os_mu_lock(ptr %mu_p)\n\
  call void @__zil_os_cv_signal(ptr %cv_p)\n\
  call void @__zil_os_mu_unlock(ptr %mu_p)\n\
  ret void\n\
done:\n\
  ret void\n\
}}\n\
define internal void @__zil_async_waker_wake_batch(ptr %wakes, i32 %count) {{\n\
entry:\n\
  br label %loop\n\
loop:\n\
  %i = phi i32 [ 0, %entry ], [ %i1, %next ]\n\
  %hd = phi ptr [ null, %entry ], [ %hd_next, %next ]\n\
  %tl = phi ptr [ null, %entry ], [ %tl_next, %next ]\n\
  %cn = phi i32 [ 0, %entry ], [ %cn_next, %next ]\n\
  %more = icmp slt i32 %i, %count\n\
  br i1 %more, label %body, label %flush\n\
body:\n\
  %i64 = sext i32 %i to i64\n\
  %wp = getelementptr inbounds ptr, ptr %wakes, i64 %i64\n\
  %w = load ptr, ptr %wp\n\
  %is_null = icmp eq ptr %w, null\n\
  br i1 %is_null, label %next, label %cas_loop\n\
cas_loop:\n\
  %st_p = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 0\n\
  %cur = load atomic i32, ptr %st_p acquire, align 4\n\
  %is_idle = icmp eq i32 %cur, 0\n\
  br i1 %is_idle, label %try_idle, label %check_run\n\
try_idle:\n\
  %r0 = cmpxchg ptr %st_p, i32 0, i32 2 seq_cst acquire\n\
  %ok0 = extractvalue {{ i32, i1 }} %r0, 1\n\
  br i1 %ok0, label %dispatch, label %cas_loop\n\
check_run:\n\
  %is_run = icmp eq i32 %cur, 1\n\
  br i1 %is_run, label %try_run, label %next\n\
try_run:\n\
  %r1 = cmpxchg ptr %st_p, i32 1, i32 2 acq_rel acquire\n\
  %ok1 = extractvalue {{ i32, i1 }} %r1, 1\n\
  br i1 %ok1, label %next, label %cas_loop\n\
dispatch:\n\
  %kp = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 1\n\
  %kind = load i32, ptr %kp\n\
  %is_pool = icmp eq i32 %kind, 0\n\
  br i1 %is_pool, label %link_pool, label %wake_non_pool\n\
link_pool:\n\
  %nx_p = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 4\n\
  store ptr null, ptr %nx_p\n\
  %first_in = icmp eq ptr %hd, null\n\
  br i1 %first_in, label %set_first, label %append_tl\n\
set_first:\n\
  br label %next\n\
append_tl:\n\
  %tl_nx = getelementptr inbounds %__zil_waker, ptr %tl, i32 0, i32 4\n\
  store ptr %w, ptr %tl_nx\n\
  %cn1 = add i32 %cn, 1\n\
  br label %next\n\
wake_non_pool:\n\
  %is_pin = icmp eq i32 %kind, 1\n\
  br i1 %is_pin, label %wake_pin, label %check_serial\n\
check_serial:\n\
  %is_ser = icmp eq i32 %kind, 3\n\
  br i1 %is_ser, label %wake_serial, label %wake_root\n\
wake_serial:\n\
  %sowp = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 3\n\
  %sexec = load ptr, ptr %sowp\n\
  call void @__zil_serial_exec_enqueue(ptr %sexec, ptr %w)\n\
  br label %next\n\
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
  br label %next\n\
wake_root:\n\
  %tp = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 2\n\
  %rs = load ptr, ptr %tp\n\
  %slp_p = getelementptr inbounds {{ [8 x i64], [8 x i64], i32 }}, ptr %rs, i32 0, i32 2\n\
  %slp = load atomic i32, ptr %slp_p seq_cst, align 4\n\
  %need_sig = icmp ne i32 %slp, 0\n\
  br i1 %need_sig, label %wake_root_cv, label %next\n\
wake_root_cv:\n\
  %mu_p = getelementptr inbounds {{ [8 x i64], [8 x i64], i32 }}, ptr %rs, i32 0, i32 0\n\
  %cv_p = getelementptr inbounds {{ [8 x i64], [8 x i64], i32 }}, ptr %rs, i32 0, i32 1\n\
  call void @__zil_os_mu_lock(ptr %mu_p)\n\
  call void @__zil_os_cv_signal(ptr %cv_p)\n\
  call void @__zil_os_mu_unlock(ptr %mu_p)\n\
  br label %next\n\
next:\n\
  %hd_next = phi ptr [ %hd, %body ], [ %hd, %check_run ], [ %hd, %try_run ], [ %w, %set_first ], [ %hd, %append_tl ], [ %hd, %wake_serial ], [ %hd, %wake_owner ], [ %hd, %wake_root ], [ %hd, %wake_root_cv ]\n\
  %tl_next = phi ptr [ %tl, %body ], [ %tl, %check_run ], [ %tl, %try_run ], [ %w, %set_first ], [ %w, %append_tl ], [ %tl, %wake_serial ], [ %tl, %wake_owner ], [ %tl, %wake_root ], [ %tl, %wake_root_cv ]\n\
  %cn_next = phi i32 [ %cn, %body ], [ %cn, %check_run ], [ %cn, %try_run ], [ 1, %set_first ], [ %cn1, %append_tl ], [ %cn, %wake_serial ], [ %cn, %wake_owner ], [ %cn, %wake_root ], [ %cn, %wake_root_cv ]\n\
  %i1 = add i32 %i, 1\n\
  br label %loop\n\
flush:\n\
  %has_chain = icmp sgt i32 %cn, 0\n\
  br i1 %has_chain, label %do_flush, label %unpin_loop\n\
do_flush:\n\
  call void @__zil_async_pool_enqueue_chain(ptr %hd, ptr %tl, i32 %cn)\n\
  br label %unpin_loop\n\
unpin_loop:\n\
  %ui = phi i32 [ 0, %flush ], [ 0, %do_flush ], [ %ui1, %unpin_step ]\n\
  %umore = icmp slt i32 %ui, %count\n\
  br i1 %umore, label %unpin_step, label %done\n\
unpin_step:\n\
  %ui64 = sext i32 %ui to i64\n\
  %uwp = getelementptr inbounds ptr, ptr %wakes, i64 %ui64\n\
  %uw = load ptr, ptr %uwp\n\
  call void @__zil_async_waker_unpin(ptr %uw)\n\
  %ui1 = add i32 %ui, 1\n\
  br label %unpin_loop\n\
done:\n\
  ret void\n\
}}\n\
define internal ptr @__zil_async_waker_wake_batch_local(i32 %wid, ptr %wakes, i32 %count) {{\n\
entry:\n\
  br label %loop\n\
loop:\n\
  %i = phi i32 [ 0, %entry ], [ %i1, %next ]\n\
  %first_out = phi ptr [ null, %entry ], [ %fo_next, %next ]\n\
  %hd = phi ptr [ null, %entry ], [ %hd_next, %next ]\n\
  %tl = phi ptr [ null, %entry ], [ %tl_next, %next ]\n\
  %cn = phi i32 [ 0, %entry ], [ %cn_next, %next ]\n\
  %more = icmp slt i32 %i, %count\n\
  br i1 %more, label %body, label %flush\n\
body:\n\
  %i64 = sext i32 %i to i64\n\
  %wp = getelementptr inbounds ptr, ptr %wakes, i64 %i64\n\
  %w = load ptr, ptr %wp\n\
  %is_null = icmp eq ptr %w, null\n\
  br i1 %is_null, label %next, label %cas_loop\n\
cas_loop:\n\
  %st_p = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 0\n\
  %cur = load atomic i32, ptr %st_p acquire, align 4\n\
  %is_idle = icmp eq i32 %cur, 0\n\
  br i1 %is_idle, label %try_idle, label %check_run\n\
try_idle:\n\
  %r0 = cmpxchg ptr %st_p, i32 0, i32 2 seq_cst acquire\n\
  %ok0 = extractvalue {{ i32, i1 }} %r0, 1\n\
  br i1 %ok0, label %dispatch, label %cas_loop\n\
check_run:\n\
  %is_run = icmp eq i32 %cur, 1\n\
  br i1 %is_run, label %try_run, label %next\n\
try_run:\n\
  %r1 = cmpxchg ptr %st_p, i32 1, i32 2 acq_rel acquire\n\
  %ok1 = extractvalue {{ i32, i1 }} %r1, 1\n\
  br i1 %ok1, label %next, label %cas_loop\n\
dispatch:\n\
  %kp = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 1\n\
  %kind = load i32, ptr %kp\n\
  %is_pool = icmp eq i32 %kind, 0\n\
  br i1 %is_pool, label %take_pool, label %wake_non_pool\n\
take_pool:\n\
  %nx_p = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 4\n\
  store ptr null, ptr %nx_p\n\
  %no_first = icmp eq ptr %first_out, null\n\
  br i1 %no_first, label %set_fo, label %link_pool\n\
set_fo:\n\
  br label %next\n\
link_pool:\n\
  %first_in = icmp eq ptr %hd, null\n\
  br i1 %first_in, label %set_first, label %append_tl\n\
set_first:\n\
  br label %next\n\
append_tl:\n\
  %tl_nx = getelementptr inbounds %__zil_waker, ptr %tl, i32 0, i32 4\n\
  store ptr %w, ptr %tl_nx\n\
  %cn1 = add i32 %cn, 1\n\
  br label %next\n\
wake_non_pool:\n\
  %is_pin = icmp eq i32 %kind, 1\n\
  br i1 %is_pin, label %wake_pin, label %check_serial\n\
check_serial:\n\
  %is_ser = icmp eq i32 %kind, 3\n\
  br i1 %is_ser, label %wake_serial, label %wake_root\n\
wake_serial:\n\
  %sowp = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 3\n\
  %sexec = load ptr, ptr %sowp\n\
  call void @__zil_serial_exec_enqueue(ptr %sexec, ptr %w)\n\
  br label %next\n\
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
  br label %next\n\
wake_root:\n\
  %tp = getelementptr inbounds %__zil_waker, ptr %w, i32 0, i32 2\n\
  %rs = load ptr, ptr %tp\n\
  %slp_p = getelementptr inbounds {{ [8 x i64], [8 x i64], i32 }}, ptr %rs, i32 0, i32 2\n\
  %slp = load atomic i32, ptr %slp_p seq_cst, align 4\n\
  %need_sig = icmp ne i32 %slp, 0\n\
  br i1 %need_sig, label %wake_root_cv, label %next\n\
wake_root_cv:\n\
  %mu_p = getelementptr inbounds {{ [8 x i64], [8 x i64], i32 }}, ptr %rs, i32 0, i32 0\n\
  %cv_p = getelementptr inbounds {{ [8 x i64], [8 x i64], i32 }}, ptr %rs, i32 0, i32 1\n\
  call void @__zil_os_mu_lock(ptr %mu_p)\n\
  call void @__zil_os_cv_signal(ptr %cv_p)\n\
  call void @__zil_os_mu_unlock(ptr %mu_p)\n\
  br label %next\n\
next:\n\
  %fo_next = phi ptr [ %first_out, %body ], [ %first_out, %check_run ], [ %first_out, %try_run ], [ %w, %set_fo ], [ %first_out, %set_first ], [ %first_out, %append_tl ], [ %first_out, %wake_serial ], [ %first_out, %wake_owner ], [ %first_out, %wake_root ], [ %first_out, %wake_root_cv ]\n\
  %hd_next = phi ptr [ %hd, %body ], [ %hd, %check_run ], [ %hd, %try_run ], [ %hd, %set_fo ], [ %w, %set_first ], [ %hd, %append_tl ], [ %hd, %wake_serial ], [ %hd, %wake_owner ], [ %hd, %wake_root ], [ %hd, %wake_root_cv ]\n\
  %tl_next = phi ptr [ %tl, %body ], [ %tl, %check_run ], [ %tl, %try_run ], [ %tl, %set_fo ], [ %w, %set_first ], [ %w, %append_tl ], [ %tl, %wake_serial ], [ %tl, %wake_owner ], [ %tl, %wake_root ], [ %tl, %wake_root_cv ]\n\
  %cn_next = phi i32 [ %cn, %body ], [ %cn, %check_run ], [ %cn, %try_run ], [ %cn, %set_fo ], [ 1, %set_first ], [ %cn1, %append_tl ], [ %cn, %wake_serial ], [ %cn, %wake_owner ], [ %cn, %wake_root ], [ %cn, %wake_root_cv ]\n\
  %i1 = add i32 %i, 1\n\
  br label %loop\n\
flush:\n\
  %has_chain = icmp sgt i32 %cn, 0\n\
  br i1 %has_chain, label %do_flush, label %unpin_loop\n\
do_flush:\n\
  call void @__zil_async_pool_dispatch_batch(i32 %wid, ptr %hd, ptr %tl, i32 %cn)\n\
  br label %unpin_loop\n\
unpin_loop:\n\
  %ui = phi i32 [ 0, %flush ], [ 0, %do_flush ], [ %ui1, %unpin_step ]\n\
  %umore = icmp slt i32 %ui, %count\n\
  br i1 %umore, label %unpin_step, label %done\n\
unpin_step:\n\
  %ui64 = sext i32 %ui to i64\n\
  %uwp = getelementptr inbounds ptr, ptr %wakes, i64 %ui64\n\
  %uw = load ptr, ptr %uwp\n\
  call void @__zil_async_waker_unpin(ptr %uw)\n\
  %ui1 = add i32 %ui, 1\n\
  br label %unpin_loop\n\
done:\n\
  ret ptr %first_out\n\
}}\n\
define {linkage}void @__zil_async_yield_cur() {{\n\
entry:\n\
  %w = load ptr, ptr @__zil_tls_cur_waker\n\
  call void @__zil_async_waker_wake(ptr %w)\n\
  ret void\n\
}}\n\
define {linkage}i32 @__zil_async_block_on(ptr %frame, ptr %poll_fn, ptr %out_ret) {{\n\
entry:\n\
  %rs = alloca {{ [8 x i64], [8 x i64], i32 }}\n\
  store {{ [8 x i64], [8 x i64], i32 }} zeroinitializer, ptr %rs\n\
  %mu_p = getelementptr inbounds {{ [8 x i64], [8 x i64], i32 }}, ptr %rs, i32 0, i32 0\n\
  %cv_p = getelementptr inbounds {{ [8 x i64], [8 x i64], i32 }}, ptr %rs, i32 0, i32 1\n\
  %slp_p = getelementptr inbounds {{ [8 x i64], [8 x i64], i32 }}, ptr %rs, i32 0, i32 2\n\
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
  br i1 %parked, label %spin_wait, label %poll_loop\n\
spin_wait:\n\
  %sp_i = phi i32 [ 0, %try_park ], [ %sp_next, %spin_more ]\n\
  %s_sp = load atomic i32, ptr %st_p acquire, align 4\n\
  %sp_woke = icmp ne i32 %s_sp, 0\n\
  br i1 %sp_woke, label %poll_loop, label %spin_more\n\
spin_more:\n\
  %sp_next = add i32 %sp_i, 1\n\
  %sp_cont = icmp slt i32 %sp_next, 256\n\
  br i1 %sp_cont, label %spin_wait, label %sleep_enter\n\
sleep_enter:\n\
  call void @__zil_os_mu_lock(ptr %mu_p)\n\
  %__slp1 = atomicrmw xchg ptr %slp_p, i32 1 seq_cst, align 4\n\
  br label %sleep_check\n\
sleep_check:\n\
  %s_now = load atomic i32, ptr %st_p seq_cst, align 4\n\
  %still_idle = icmp eq i32 %s_now, 0\n\
  br i1 %still_idle, label %do_wait, label %sleep_exit\n\
do_wait:\n\
  call void @__zil_os_cv_wait(ptr %cv_p, ptr %mu_p)\n\
  br label %sleep_check\n\
sleep_exit:\n\
  store atomic i32 0, ptr %slp_p release, align 4\n\
  call void @__zil_os_mu_unlock(ptr %mu_p)\n\
  br label %poll_loop\n\
finish:\n\
  store atomic i32 3, ptr %st_p release, align 4\n\
  call void @__zil_async_waker_wait_quiesce(ptr %w)\n\
  store ptr %prev_w, ptr @__zil_tls_cur_waker\n\
  ret i32 %pst\n\
}}\n"
    );
}
