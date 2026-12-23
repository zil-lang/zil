//! 64-shard async wait table with zero-allocation per-frame `%__zil_wait_node`
//! registration (`__zil_async_park_i32`, `__zil_async_park_i64`,
//! `__zil_async_wake_addr`, `__zil_async_node_disarm`).
//!
//! `%__zil_park_bucket = type { [8 x i64] mu, ptr head, ptr tail, i32 waiters, i32 _pad0, [5 x i64] _pad1 }` (128 bytes)
//! `%__zil_wait_node = type { i32 in_list, i32 heap_idx, i32 timer_armed, i32 _pad, ptr waker, ptr addr, ptr bucket, ptr next, ptr prev, i64 deadline_ns }`

use std::fmt::Write as _;

pub(super) fn emit_defs(out: &mut String, linkage: &str, uses_async_io: bool) {
    let io_disarm_tail = if uses_async_io {
        "  br label %chk_io\n\
chk_io:\n\
  %io_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 3\n\
  %io_sl = load atomic i32, ptr %io_p acquire, align 4\n\
  %has_io = icmp sgt i32 %io_sl, 0\n\
  br i1 %has_io, label %disarm_io, label %done\n\
disarm_io:\n\
  call void @__zil_async_io_disarm(ptr %node)\n\
  br label %done\n"
    } else {
        "  br label %done\n"
    };
    let io_chk_target = if uses_async_io { "%chk_io" } else { "%done" };
    let _ = write!(
        out,
        "\n@__zil_park_buckets = internal global [64 x %__zil_park_bucket] zeroinitializer, align 64\n\
@__zil_tls_fence = internal thread_local global i32 0\n\
define internal void @__zil_park_lock(ptr %mu) {{\n\
entry:\n\
  %r0 = cmpxchg ptr %mu, i32 0, i32 1 acquire monotonic\n\
  %ok0 = extractvalue {{ i32, i1 }} %r0, 1\n\
  br i1 %ok0, label %done, label %spin\n\
spin:\n\
  call void @llvm.x86.sse2.pause()\n\
  %v = load atomic i32, ptr %mu monotonic, align 4\n\
  %free = icmp eq i32 %v, 0\n\
  br i1 %free, label %retry, label %spin\n\
retry:\n\
  %r1 = cmpxchg ptr %mu, i32 0, i32 1 acquire monotonic\n\
  %ok1 = extractvalue {{ i32, i1 }} %r1, 1\n\
  br i1 %ok1, label %done, label %spin\n\
done:\n\
  ret void\n\
}}\n\
define internal void @__zil_park_unlock(ptr %mu) {{\n\
entry:\n\
  store atomic i32 0, ptr %mu release, align 4\n\
  ret void\n\
}}\n\
define internal ptr @__zil_park_bucket_for(ptr %addr) {{\n\
entry:\n\
  %ai = ptrtoint ptr %addr to i64\n\
  %s1 = lshr i64 %ai, 4\n\
  %s2 = lshr i64 %ai, 12\n\
  %x = xor i64 %s1, %s2\n\
  %idx = and i64 %x, 63\n\
  %b = getelementptr inbounds [64 x %__zil_park_bucket], ptr @__zil_park_buckets, i64 0, i64 %idx\n\
  ret ptr %b\n\
}}\n\
define internal void @__zil_park_unlink_locked(ptr %b, ptr %node) {{\n\
entry:\n\
  %wc_p = getelementptr inbounds %__zil_park_bucket, ptr %b, i32 0, i32 3\n\
  %__wdec = atomicrmw sub ptr %wc_p, i32 1 release, align 4\n\
  %nx_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 7\n\
  %pv_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 8\n\
  %nx = load ptr, ptr %nx_p\n\
  %pv = load ptr, ptr %pv_p\n\
  store ptr null, ptr %nx_p\n\
  store ptr null, ptr %pv_p\n\
  %has_pv = icmp ne ptr %pv, null\n\
  br i1 %has_pv, label %fix_pv, label %fix_head\n\
fix_pv:\n\
  %pv_nx_p = getelementptr inbounds %__zil_wait_node, ptr %pv, i32 0, i32 7\n\
  store ptr %nx, ptr %pv_nx_p\n\
  br label %after_pv\n\
fix_head:\n\
  %hd_p = getelementptr inbounds %__zil_park_bucket, ptr %b, i32 0, i32 1\n\
  store ptr %nx, ptr %hd_p\n\
  br label %after_pv\n\
after_pv:\n\
  %has_nx = icmp ne ptr %nx, null\n\
  br i1 %has_nx, label %fix_nx, label %fix_tail\n\
fix_nx:\n\
  %nx_pv_p = getelementptr inbounds %__zil_wait_node, ptr %nx, i32 0, i32 8\n\
  store ptr %pv, ptr %nx_pv_p\n\
  br label %publish_unlinked\n\
fix_tail:\n\
  %tl_p = getelementptr inbounds %__zil_park_bucket, ptr %b, i32 0, i32 2\n\
  store ptr %pv, ptr %tl_p\n\
  br label %publish_unlinked\n\
publish_unlinked:\n\
  %in_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 0\n\
  store atomic i32 0, ptr %in_p release, align 4\n\
  ret void\n\
}}\n\
define {linkage}void @__zil_async_node_disarm(ptr %node) {{\n\
entry:\n\
  %is_null = icmp eq ptr %node, null\n\
  br i1 %is_null, label %done, label %chk_b\n\
chk_b:\n\
  %bp_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 6\n\
  %b = load ptr, ptr %bp_p\n\
  %has_b = icmp ne ptr %b, null\n\
  br i1 %has_b, label %chk_in_fast, label %chk_t\n\
chk_in_fast:\n\
  %in_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 0\n\
  %in_fast = load atomic i32, ptr %in_p acquire, align 4\n\
  %still_in = icmp ne i32 %in_fast, 0\n\
  br i1 %still_in, label %unpark_b, label %clear_b\n\
unpark_b:\n\
  %mu_p = getelementptr inbounds %__zil_park_bucket, ptr %b, i32 0, i32 0\n\
  call void @__zil_park_lock(ptr %mu_p)\n\
  %in_v = load atomic i32, ptr %in_p acquire, align 4\n\
  %linked = icmp ne i32 %in_v, 0\n\
  br i1 %linked, label %do_unlink, label %unlock_b\n\
do_unlink:\n\
  call void @__zil_park_unlink_locked(ptr %b, ptr %node)\n\
  br label %unlock_b\n\
unlock_b:\n\
  call void @__zil_park_unlock(ptr %mu_p)\n\
  br label %clear_b\n\
clear_b:\n\
  store ptr null, ptr %bp_p\n\
  br label %chk_t\n\
chk_t:\n\
  %ta_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 2\n\
  %ta = load i32, ptr %ta_p\n\
  %has_t = icmp ne i32 %ta, 0\n\
  br i1 %has_t, label %disarm_t, label {io_chk_target}\n\
disarm_t:\n\
  call void @__zil_async_timer_disarm(ptr %node)\n\
{io_disarm_tail}\
done:\n\
  ret void\n\
}}\n\
define {linkage}i32 @__zil_async_park_i32(ptr %node, ptr %addr, i32 %expected, ptr %cancel_ptr) {{\n\
entry:\n\
  call void @__zil_async_node_disarm(ptr %node)\n\
  %has_c = icmp ne ptr %cancel_ptr, null\n\
  br i1 %has_c, label %chk_c1, label %do_park\n\
chk_c1:\n\
  %c1 = load atomic i32, ptr %cancel_ptr acquire, align 4\n\
  %is_c1 = icmp ne i32 %c1, 0\n\
  br i1 %is_c1, label %ret_canc, label %do_park\n\
do_park:\n\
  %b = call ptr @__zil_park_bucket_for(ptr %addr)\n\
  %mu_p = getelementptr inbounds %__zil_park_bucket, ptr %b, i32 0, i32 0\n\
  %wc_p = getelementptr inbounds %__zil_park_bucket, ptr %b, i32 0, i32 3\n\
  call void @__zil_park_lock(ptr %mu_p)\n\
  %__winc = atomicrmw add ptr %wc_p, i32 1 seq_cst, align 4\n\
  %cur = load atomic i32, ptr %addr seq_cst, align 4\n\
  %same = icmp eq i32 %cur, %expected\n\
  br i1 %same, label %link_in, label %changed\n\
changed:\n\
  %__wdec = atomicrmw sub ptr %wc_p, i32 1 release, align 4\n\
  call void @__zil_park_unlock(ptr %mu_p)\n\
  ret i32 0\n\
link_in:\n\
  %w = call ptr @__zil_async_cur_waker()\n\
  %in_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 0\n\
  %wp = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 4\n\
  %ap = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 5\n\
  %bp = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 6\n\
  %nx_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 7\n\
  %pv_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 8\n\
  store atomic i32 1, ptr %in_p release, align 4\n\
  store ptr %w, ptr %wp\n\
  store ptr %addr, ptr %ap\n\
  store ptr %b, ptr %bp\n\
  store ptr null, ptr %nx_p\n\
  %tl_p = getelementptr inbounds %__zil_park_bucket, ptr %b, i32 0, i32 2\n\
  %tl = load ptr, ptr %tl_p\n\
  store ptr %tl, ptr %pv_p\n\
  %empty = icmp eq ptr %tl, null\n\
  br i1 %empty, label %ins_empty, label %ins_tail\n\
ins_empty:\n\
  %hd_p = getelementptr inbounds %__zil_park_bucket, ptr %b, i32 0, i32 1\n\
  store ptr %node, ptr %hd_p\n\
  store ptr %node, ptr %tl_p\n\
  br label %after_ins\n\
ins_tail:\n\
  %t_nx = getelementptr inbounds %__zil_wait_node, ptr %tl, i32 0, i32 7\n\
  store ptr %node, ptr %t_nx\n\
  store ptr %node, ptr %tl_p\n\
  br label %after_ins\n\
after_ins:\n\
  call void @__zil_park_unlock(ptr %mu_p)\n\
  br i1 %has_c, label %chk_c2, label %ret_pend\n\
chk_c2:\n\
  %c2 = load atomic i32, ptr %cancel_ptr acquire, align 4\n\
  %is_c2 = icmp ne i32 %c2, 0\n\
  br i1 %is_c2, label %cancel_after, label %ret_pend\n\
cancel_after:\n\
  call void @__zil_async_node_disarm(ptr %node)\n\
  ret i32 2\n\
ret_pend:\n\
  ret i32 1\n\
ret_canc:\n\
  ret i32 2\n\
}}\n\
define {linkage}i32 @__zil_async_park_i64(ptr %node, ptr %addr, i64 %expected, ptr %cancel_ptr) {{\n\
entry:\n\
  call void @__zil_async_node_disarm(ptr %node)\n\
  %has_c = icmp ne ptr %cancel_ptr, null\n\
  br i1 %has_c, label %chk_c1, label %do_park\n\
chk_c1:\n\
  %c1 = load atomic i32, ptr %cancel_ptr acquire, align 4\n\
  %is_c1 = icmp ne i32 %c1, 0\n\
  br i1 %is_c1, label %ret_canc, label %do_park\n\
do_park:\n\
  %b = call ptr @__zil_park_bucket_for(ptr %addr)\n\
  %mu_p = getelementptr inbounds %__zil_park_bucket, ptr %b, i32 0, i32 0\n\
  %wc_p = getelementptr inbounds %__zil_park_bucket, ptr %b, i32 0, i32 3\n\
  call void @__zil_park_lock(ptr %mu_p)\n\
  %__winc = atomicrmw add ptr %wc_p, i32 1 seq_cst, align 4\n\
  %cur = load atomic i64, ptr %addr seq_cst, align 8\n\
  %same = icmp eq i64 %cur, %expected\n\
  br i1 %same, label %link_in, label %changed\n\
changed:\n\
  %__wdec = atomicrmw sub ptr %wc_p, i32 1 release, align 4\n\
  call void @__zil_park_unlock(ptr %mu_p)\n\
  ret i32 0\n\
link_in:\n\
  %w = call ptr @__zil_async_cur_waker()\n\
  %in_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 0\n\
  %wp = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 4\n\
  %ap = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 5\n\
  %bp = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 6\n\
  %nx_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 7\n\
  %pv_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 8\n\
  store atomic i32 1, ptr %in_p release, align 4\n\
  store ptr %w, ptr %wp\n\
  store ptr %addr, ptr %ap\n\
  store ptr %b, ptr %bp\n\
  store ptr null, ptr %nx_p\n\
  %tl_p = getelementptr inbounds %__zil_park_bucket, ptr %b, i32 0, i32 2\n\
  %tl = load ptr, ptr %tl_p\n\
  store ptr %tl, ptr %pv_p\n\
  %empty = icmp eq ptr %tl, null\n\
  br i1 %empty, label %ins_empty, label %ins_tail\n\
ins_empty:\n\
  %hd_p = getelementptr inbounds %__zil_park_bucket, ptr %b, i32 0, i32 1\n\
  store ptr %node, ptr %hd_p\n\
  store ptr %node, ptr %tl_p\n\
  br label %after_ins\n\
ins_tail:\n\
  %t_nx = getelementptr inbounds %__zil_wait_node, ptr %tl, i32 0, i32 7\n\
  store ptr %node, ptr %t_nx\n\
  store ptr %node, ptr %tl_p\n\
  br label %after_ins\n\
after_ins:\n\
  call void @__zil_park_unlock(ptr %mu_p)\n\
  br i1 %has_c, label %chk_c2, label %ret_pend\n\
chk_c2:\n\
  %c2 = load atomic i32, ptr %cancel_ptr acquire, align 4\n\
  %is_c2 = icmp ne i32 %c2, 0\n\
  br i1 %is_c2, label %cancel_after, label %ret_pend\n\
cancel_after:\n\
  call void @__zil_async_node_disarm(ptr %node)\n\
  ret i32 2\n\
ret_pend:\n\
  ret i32 1\n\
ret_canc:\n\
  ret i32 2\n\
}}\n\
define {linkage}void @__zil_async_wake_addr(ptr %addr, i1 %all) {{\n\
entry:\n\
  %__tf = atomicrmw add ptr @__zil_tls_fence, i32 0 seq_cst, align 4\n\
  %b = call ptr @__zil_park_bucket_for(ptr %addr)\n\
  %wc_p = getelementptr inbounds %__zil_park_bucket, ptr %b, i32 0, i32 3\n\
  %wc = load atomic i32, ptr %wc_p seq_cst, align 4\n\
  %has_w = icmp sgt i32 %wc, 0\n\
  br i1 %has_w, label %start, label %done\n\
start:\n\
  %batch = alloca [256 x ptr]\n\
  %mu_p = getelementptr inbounds %__zil_park_bucket, ptr %b, i32 0, i32 0\n\
  %hd_p = getelementptr inbounds %__zil_park_bucket, ptr %b, i32 0, i32 1\n\
  br label %outer\n\
outer:\n\
  call void @__zil_park_lock(ptr %mu_p)\n\
  %hd = load ptr, ptr %hd_p\n\
  br label %scan\n\
scan:\n\
  %cur = phi ptr [ %hd, %outer ], [ %next, %advance ]\n\
  %cnt = phi i32 [ 0, %outer ], [ %cnt_next, %advance ]\n\
  %end = icmp eq ptr %cur, null\n\
  br i1 %end, label %unlock_wake, label %visit\n\
visit:\n\
  %nx_p = getelementptr inbounds %__zil_wait_node, ptr %cur, i32 0, i32 7\n\
  %next = load ptr, ptr %nx_p\n\
  %ap = getelementptr inbounds %__zil_wait_node, ptr %cur, i32 0, i32 5\n\
  %na = load ptr, ptr %ap\n\
  %match = icmp eq ptr %na, %addr\n\
  br i1 %match, label %take, label %advance\n\
take:\n\
  %wp = getelementptr inbounds %__zil_wait_node, ptr %cur, i32 0, i32 4\n\
  %w = load ptr, ptr %wp\n\
  call void @__zil_async_waker_pin(ptr %w)\n\
  call void @__zil_park_unlink_locked(ptr %b, ptr %cur)\n\
  %c64 = sext i32 %cnt to i64\n\
  %slot = getelementptr inbounds [256 x ptr], ptr %batch, i64 0, i64 %c64\n\
  store ptr %w, ptr %slot\n\
  %cnt1 = add i32 %cnt, 1\n\
  %stop_one = xor i1 %all, true\n\
  %batch_full = icmp eq i32 %cnt1, 256\n\
  %stop_now = or i1 %stop_one, %batch_full\n\
  br i1 %stop_now, label %unlock_wake_full, label %advance\n\
advance:\n\
  %cnt_next = phi i32 [ %cnt, %visit ], [ %cnt1, %take ]\n\
  br label %scan\n\
unlock_wake_full:\n\
  call void @__zil_park_unlock(ptr %mu_p)\n\
  br label %wake_loop\n\
unlock_wake:\n\
  call void @__zil_park_unlock(ptr %mu_p)\n\
  br label %wake_loop\n\
wake_loop:\n\
  %total = phi i32 [ %cnt1, %unlock_wake_full ], [ %cnt, %unlock_wake ]\n\
  %more_batches = phi i1 [ %batch_full, %unlock_wake_full ], [ false, %unlock_wake ]\n\
  %is_multi = icmp sgt i32 %total, 1\n\
  br i1 %is_multi, label %multi_iter, label %single_iter\n\
single_iter:\n\
  %has_one = icmp eq i32 %total, 1\n\
  br i1 %has_one, label %do_one, label %after_batch\n\
do_one:\n\
  %wsl0 = getelementptr inbounds [256 x ptr], ptr %batch, i64 0, i64 0\n\
  %wk0 = load ptr, ptr %wsl0\n\
  call void @__zil_async_waker_wake(ptr %wk0)\n\
  call void @__zil_async_waker_unpin(ptr %wk0)\n\
  br label %after_batch\n\
multi_iter:\n\
  %wi = phi i32 [ 0, %wake_loop ], [ %wi_next, %m_adv ]\n\
  %ch_hd = phi ptr [ null, %wake_loop ], [ %ch_hd_next, %m_adv ]\n\
  %ch_tl = phi ptr [ null, %wake_loop ], [ %ch_tl_next, %m_adv ]\n\
  %ch_n = phi i32 [ 0, %wake_loop ], [ %ch_n_next, %m_adv ]\n\
  %w_more = icmp slt i32 %wi, %total\n\
  br i1 %w_more, label %m_step, label %flush_chain\n\
m_step:\n\
  %wi64 = sext i32 %wi to i64\n\
  %wsl = getelementptr inbounds [256 x ptr], ptr %batch, i64 0, i64 %wi64\n\
  %wk = load ptr, ptr %wsl\n\
  %is_wn = icmp eq ptr %wk, null\n\
  br i1 %is_wn, label %m_adv, label %m_chk_kind\n\
m_chk_kind:\n\
  %wkp = getelementptr inbounds %__zil_waker, ptr %wk, i32 0, i32 1\n\
  %wkind = load i32, ptr %wkp\n\
  %is_pool = icmp eq i32 %wkind, 0\n\
  br i1 %is_pool, label %m_cas_loop, label %m_non_pool\n\
m_cas_loop:\n\
  %wst_p = getelementptr inbounds %__zil_waker, ptr %wk, i32 0, i32 0\n\
  %wcur = load atomic i32, ptr %wst_p acquire, align 4\n\
  %wis_idle = icmp eq i32 %wcur, 0\n\
  br i1 %wis_idle, label %m_try_idle, label %m_chk_run\n\
m_try_idle:\n\
  %mr0 = cmpxchg ptr %wst_p, i32 0, i32 2 seq_cst acquire\n\
  %mok0 = extractvalue {{ i32, i1 }} %mr0, 1\n\
  br i1 %mok0, label %m_link_pool, label %m_cas_loop\n\
m_chk_run:\n\
  %wis_run = icmp eq i32 %wcur, 1\n\
  br i1 %wis_run, label %m_try_run, label %m_adv\n\
m_try_run:\n\
  %mr1 = cmpxchg ptr %wst_p, i32 1, i32 2 acq_rel acquire\n\
  %mok1 = extractvalue {{ i32, i1 }} %mr1, 1\n\
  br i1 %mok1, label %m_adv, label %m_cas_loop\n\
m_link_pool:\n\
  %wnx_p = getelementptr inbounds %__zil_waker, ptr %wk, i32 0, i32 4\n\
  store ptr %ch_hd, ptr %wnx_p\n\
  %was_empty = icmp eq ptr %ch_tl, null\n\
  %new_tl = select i1 %was_empty, ptr %wk, ptr %ch_tl\n\
  %new_n = add i32 %ch_n, 1\n\
  br label %m_adv\n\
m_non_pool:\n\
  call void @__zil_async_waker_wake(ptr %wk)\n\
  br label %m_adv\n\
m_adv:\n\
  %ch_hd_next = phi ptr [ %ch_hd, %m_step ], [ %ch_hd, %m_chk_run ], [ %ch_hd, %m_try_run ], [ %wk, %m_link_pool ], [ %ch_hd, %m_non_pool ]\n\
  %ch_tl_next = phi ptr [ %ch_tl, %m_step ], [ %ch_tl, %m_chk_run ], [ %ch_tl, %m_try_run ], [ %new_tl, %m_link_pool ], [ %ch_tl, %m_non_pool ]\n\
  %ch_n_next = phi i32 [ %ch_n, %m_step ], [ %ch_n, %m_chk_run ], [ %ch_n, %m_try_run ], [ %new_n, %m_link_pool ], [ %ch_n, %m_non_pool ]\n\
  %wi_next = add i32 %wi, 1\n\
  br label %multi_iter\n\
flush_chain:\n\
  %has_ch = icmp sgt i32 %ch_n, 0\n\
  br i1 %has_ch, label %do_flush, label %unpin_batch\n\
do_flush:\n\
  call void @__zil_async_pool_enqueue_chain(ptr %ch_hd, ptr %ch_tl, i32 %ch_n)\n\
  br label %unpin_batch\n\
unpin_batch:\n\
  %ui = phi i32 [ 0, %flush_chain ], [ 0, %do_flush ], [ %ui_next, %unpin_step ]\n\
  %umore = icmp slt i32 %ui, %total\n\
  br i1 %umore, label %unpin_step, label %after_batch\n\
unpin_step:\n\
  %ui64 = sext i32 %ui to i64\n\
  %uwsl = getelementptr inbounds [256 x ptr], ptr %batch, i64 0, i64 %ui64\n\
  %uwk = load ptr, ptr %uwsl\n\
  call void @__zil_async_waker_unpin(ptr %uwk)\n\
  %ui_next = add i32 %ui, 1\n\
  br label %unpin_batch\n\
after_batch:\n\
  %cont = and i1 %all, %more_batches\n\
  br i1 %cont, label %outer, label %done\n\
done:\n\
  ret void\n\
}}\n"
    );
}
