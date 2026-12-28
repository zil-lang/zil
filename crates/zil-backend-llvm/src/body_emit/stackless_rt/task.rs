//! Structured `%__zil_async_scope` (with built-in bump-slab arena) and
//! `%__zil_async_task` spawn, cooperative pinned stepping, waiter-bit
//! elided finish, wake-driven `wait`/`cancel`/`drain`, and quiescence cleanup.
//!
//! Layout of `%__zil_async_scope`:
//! - `0: ptr head` (intrusive FIFO singly-linked list of active tasks; oldest at head)
//! - `1: i32 done_epoch` (atomic, bumped only when `waiters > 0`)
//! - `2: i32 waiters` (atomic sticky flag: 1 iff scope-epoch waiter registered)
//! - `3: ptr slab_head` (linked list of bump-allocated slab chunks; first 16 bytes = `{ ptr next, i64 _pad }`)
//! - `4: ptr bump_cur`
//! - `5: ptr bump_end`
//! - `6: i64 next_slab_sz` (starts at 4096, doubles up to 65536)
//! - `7: ptr tail` (tail of intrusive FIFO active task list; newest at tail)
//! - `8: ptr recycle_head` (free-list of finished detached contiguous task blocks)
//! - `9: i32 has_detached` (atomic sticky flag: 1 iff any handle in scope was dropped)
//! - `10: i32 has_pinned` (owner-thread sticky flag: 1 iff any pinned task was spawned in scope; occupies trailing 4-byte padding, keeping `sizeof == 72`)
//!
//! Layout of `%__zil_async_task`:
//! - `0: i32 state_word` (atomic bitfield: `bits 0..1` = `0` Running / `1` Ready / `2` Cancelled; `bit 2 (4)` = `HAS_WAITER`)
//! - `1: i32 cancel_flag` (atomic: `0` = active, `1` = cancel requested)
//! - `2: i32 pinned` (`0` = M:N pool task, `1` = cooperative owner-thread task)
//! - `3: i32 quiesced` (atomic two-token lifecycle bitfield: `bit 0 (1)` = `QUIESCED`, `bit 1 (2)` = `HAS_Q_WAITER`, `bit 2 (4)` = `HANDLE_RELEASED`, `bit 3 (8)` = `RECLAIMABLE` [both tokens released & teardown complete], `bit 4 (16)` = `EXEC_CLOSING` [host Dekker partner])
//! - `4: i32 handle_dropped` (atomic: `1` = dropping result, `2` = result drop complete; never permits slot reuse alone)
//! - `5: i32 result_consumed` (`0` = owns result if Ready, `1` = moved/dropped)
//! - `6: i32 in_step` (reentrancy guard for owner-thread cooperative stepping)
//! - `7: i64 block_cap` (byte capacity of contiguous `(task + env + res + frame)` block)
//! - `8: ptr frame` (stackless frame or direct closure env)
//! - `9: ptr poll_fn` (`i32 (ptr %frame, ptr %res_ptr, ptr %cancel_ptr)`)
//! - `10: ptr drop_fn` (`void (ptr %frame)` or `null`)
//! - `11: ptr res_ptr` (contiguous result slot or `null`)
//! - `12: ptr res_drop_fn` (`void (ptr %res_ptr)` or `null`)
//! - `13: ptr next` (intrusive list link in owning `%__zil_async_scope` or `recycle_head`)
//! - `14: ptr scope` (back-pointer to owning `%__zil_async_scope`)
//! - `15: %__zil_waker waker`
//!
//! When `uses_bounded_async == true`, two extra fields:
//! - `16: ptr group` (owning `%__zil_async_group` or `null`)
//! - `17: i32 group_released` (atomic one-shot `0 -> 1`)

use std::fmt::Write as _;

pub(super) fn emit_defs(
    out: &mut String,
    linkage: &str,
    uses_bounded_async: bool,
    no_heap: Option<zil_base::NoHeapAsyncStoragePlan>,
) {
    let pending_ir = if uses_bounded_async {
        "  call void @__zil_async_task_mark_pending(ptr %task)\n"
    } else {
        ""
    };

    // 1. `@__zil_async_scope_new`, `@__zil_async_scope_alloc`, `@__zil_async_scope_alloc_task`,
    //    `@__zil_async_scope_alloc_task_reserved`, `@__zil_async_scope_free_slabs`, `@__zil_async_scope_drop`
    if let Some(plan) = no_heap {
        let s_slots = plan.scope_slots.max(1);
        let t_slots = plan.task_slots.max(1);
        let d_slots = plan.default_task_slots.min(t_slots);
        let t_bytes = plan.task_slot_bytes.max(160);
        let t_total_bytes = t_slots.saturating_mul(t_bytes);
        let clear_slot_grp = if uses_bounded_async {
            "  %sg_clr = getelementptr inbounds %__zil_async_task, ptr %slot, i32 0, i32 16\n\
  store ptr null, ptr %sg_clr\n"
        } else {
            ""
        };
        let save_res_grp = if uses_bounded_async {
            "  %rg_p = getelementptr inbounds %__zil_async_task, ptr %res, i32 0, i32 16\n\
  %saved_rg = load ptr, ptr %rg_p\n"
        } else {
            ""
        };
        let restore_res_grp = if uses_bounded_async {
            "  store ptr %saved_rg, ptr %rg_p\n"
        } else {
            ""
        };
        let rel_list_claim_grp = if uses_bounded_async {
            "  %cur_grp = call ptr @__zil_async_task_claim_group(ptr %cur)\n"
        } else {
            ""
        };
        let rel_list_finish_grp = if uses_bounded_async {
            "  call void @__zil_async_group_finish_release(ptr %cur_grp)\n"
        } else {
            ""
        };
        let _ = write!(
            out,
            "\n@__zil_noheap_scopes = internal global [{s_slots} x %__zil_async_scope] zeroinitializer, align 8\n\
@__zil_noheap_scope_used = internal global [{s_slots} x i32] zeroinitializer, align 4\n\
@__zil_noheap_scope_busy = internal global [{s_slots} x i32] zeroinitializer, align 4\n\
@__zil_noheap_tasks = internal global [{t_slots} x [{t_bytes} x i8]] zeroinitializer, align 16\n\
@__zil_noheap_task_used = internal global [{t_slots} x i32] zeroinitializer, align 4\n\
@__zil_noheap_pool_lock = internal global i32 0, align 4\n\
define internal void @__zil_noheap_lock() {{\n\
entry:\n\
  br label %spin\n\
spin:\n\
  %v = load atomic i32, ptr @__zil_noheap_pool_lock monotonic, align 4\n\
  %busy = icmp ne i32 %v, 0\n\
  br i1 %busy, label %spin, label %try_acq\n\
try_acq:\n\
  %cas = cmpxchg ptr @__zil_noheap_pool_lock, i32 0, i32 1 acq_rel acquire\n\
  %ok = extractvalue {{ i32, i1 }} %cas, 1\n\
  br i1 %ok, label %done, label %spin\n\
done:\n\
  ret void\n\
}}\n\
define internal void @__zil_noheap_unlock() {{\n\
entry:\n\
  store atomic i32 0, ptr @__zil_noheap_pool_lock release, align 4\n\
  ret void\n\
}}\n\
define internal i1 @__zil_noheap_is_task_slot(ptr %p) {{\n\
entry:\n\
  %base_i = ptrtoint ptr @__zil_noheap_tasks to i64\n\
  %cur_i = ptrtoint ptr %p to i64\n\
  %diff = sub i64 %cur_i, %base_i\n\
  %ok = icmp ult i64 %diff, {t_total_bytes}\n\
  ret i1 %ok\n\
}}\n\
define internal void @__zil_noheap_release_slot(ptr %task) {{\n\
entry:\n\
  %base_i = ptrtoint ptr @__zil_noheap_tasks to i64\n\
  %cur_i = ptrtoint ptr %task to i64\n\
  %diff = sub i64 %cur_i, %base_i\n\
  %idx = udiv i64 %diff, {t_bytes}\n\
  %ok = icmp ult i64 %idx, {t_slots}\n\
  br i1 %ok, label %rel, label %done\n\
rel:\n\
  %up = getelementptr inbounds [{t_slots} x i32], ptr @__zil_noheap_task_used, i64 0, i64 %idx\n\
  store atomic i32 0, ptr %up release, align 4\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n\
define internal void @__zil_noheap_unreserve_slot(ptr %slot) {{\n\
entry:\n\
  call void @__zil_noheap_release_slot(ptr %slot)\n\
  ret void\n\
}}\n\
define internal void @__zil_noheap_zero_slot(ptr %slot, i64 %aligned) {{\n\
entry:\n\
  %words = lshr i64 %aligned, 3\n\
  br label %zloop\n\
zloop:\n\
  %wi = phi i64 [ 0, %entry ], [ %wi1, %zbody ]\n\
  %wmore = icmp ult i64 %wi, %words\n\
  br i1 %wmore, label %zbody, label %zdone\n\
zbody:\n\
  %ws = getelementptr inbounds i64, ptr %slot, i64 %wi\n\
  store i64 0, ptr %ws\n\
  %wi1 = add i64 %wi, 1\n\
  br label %zloop\n\
zdone:\n\
  ret void\n\
}}\n\
define internal void @__zil_noheap_scope_walk_enter(ptr %scope) {{\n\
entry:\n\
  %base_i = ptrtoint ptr @__zil_noheap_scopes to i64\n\
  %sc_i = ptrtoint ptr %scope to i64\n\
  %diff = sub i64 %sc_i, %base_i\n\
  %sz_p = getelementptr %__zil_async_scope, ptr null, i32 1\n\
  %sz = ptrtoint ptr %sz_p to i64\n\
  %idx = udiv i64 %diff, %sz\n\
  %ok = icmp ult i64 %idx, {s_slots}\n\
  br i1 %ok, label %inc, label %done\n\
inc:\n\
  call void @__zil_noheap_lock()\n\
  %bp = getelementptr inbounds [{s_slots} x i32], ptr @__zil_noheap_scope_busy, i64 0, i64 %idx\n\
  %bv = load i32, ptr %bp\n\
  %bv1 = add i32 %bv, 1\n\
  store i32 %bv1, ptr %bp\n\
  call void @__zil_noheap_unlock()\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n\
define internal void @__zil_noheap_scope_walk_exit(ptr %scope) {{\n\
entry:\n\
  %base_i = ptrtoint ptr @__zil_noheap_scopes to i64\n\
  %sc_i = ptrtoint ptr %scope to i64\n\
  %diff = sub i64 %sc_i, %base_i\n\
  %sz_p = getelementptr %__zil_async_scope, ptr null, i32 1\n\
  %sz = ptrtoint ptr %sz_p to i64\n\
  %idx = udiv i64 %diff, %sz\n\
  %ok = icmp ult i64 %idx, {s_slots}\n\
  br i1 %ok, label %dec, label %done\n\
dec:\n\
  call void @__zil_noheap_lock()\n\
  %bp = getelementptr inbounds [{s_slots} x i32], ptr @__zil_noheap_scope_busy, i64 0, i64 %idx\n\
  %bv = load i32, ptr %bp\n\
  %bv1 = sub i32 %bv, 1\n\
  store i32 %bv1, ptr %bp\n\
  %now_free = icmp eq i32 %bv1, 0\n\
  br i1 %now_free, label %chk_flush, label %unlock\n\
chk_flush:\n\
  %su_p = getelementptr inbounds [{s_slots} x i32], ptr @__zil_noheap_scope_used, i64 0, i64 %idx\n\
  %su = load atomic i32, ptr %su_p acquire, align 4\n\
  %is_open = icmp eq i32 %su, 1\n\
  %det_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 9\n\
  %det = load atomic i32, ptr %det_p acquire, align 4\n\
  %has_det = icmp ne i32 %det, 0\n\
  %do_flush = and i1 %is_open, %has_det\n\
  br i1 %do_flush, label %flush_init, label %unlock\n\
flush_init:\n\
  %hd_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 0\n\
  %tl_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 7\n\
  %hd0 = load ptr, ptr %hd_p\n\
  br label %flush_loop\n\
flush_loop:\n\
  %cur = phi ptr [ %hd0, %flush_init ], [ %nxt, %flush_next ]\n\
  %prev = phi ptr [ null, %flush_init ], [ %prev_next, %flush_next ]\n\
  %has = icmp ne ptr %cur, null\n\
  br i1 %has, label %flush_chk, label %unlock\n\
flush_chk:\n\
  %nx_p = getelementptr inbounds %__zil_async_task, ptr %cur, i32 0, i32 13\n\
  %nxt = load ptr, ptr %nx_p\n\
  %q_f = getelementptr inbounds %__zil_async_task, ptr %cur, i32 0, i32 3\n\
  %q_v = load atomic i32, ptr %q_f acquire, align 4\n\
  %q_r = and i32 %q_v, 8\n\
  %can_recl = icmp ne i32 %q_r, 0\n\
  br i1 %can_recl, label %flush_unlink, label %flush_keep\n\
flush_unlink:\n\
  %p_null = icmp eq ptr %prev, null\n\
  br i1 %p_null, label %fu_hd, label %fu_mid\n\
fu_hd:\n\
  store ptr %nxt, ptr %hd_p\n\
  br label %fu_tl\n\
fu_mid:\n\
  %pnx_p = getelementptr inbounds %__zil_async_task, ptr %prev, i32 0, i32 13\n\
  store ptr %nxt, ptr %pnx_p\n\
  br label %fu_tl\n\
fu_tl:\n\
  %is_tl = icmp eq ptr %nxt, null\n\
  br i1 %is_tl, label %fu_fix_tl, label %fu_rel\n\
fu_fix_tl:\n\
  store ptr %prev, ptr %tl_p\n\
  br label %fu_rel\n\
fu_rel:\n\
  store ptr null, ptr %nx_p\n\
{rel_list_claim_grp}\
  call void @__zil_noheap_release_slot(ptr %cur)\n\
{rel_list_finish_grp}\
  br label %flush_next\n\
flush_keep:\n\
  br label %flush_next\n\
flush_next:\n\
  %prev_next = phi ptr [ %prev, %fu_rel ], [ %cur, %flush_keep ]\n\
  br label %flush_loop\n\
unlock:\n\
  call void @__zil_noheap_unlock()\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n\
define internal i1 @__zil_noheap_reclaim_range(i64 %lo, i64 %hi) {{\n\
entry:\n\
  %base_i = ptrtoint ptr @__zil_noheap_tasks to i64\n\
  br label %s_loop\n\
s_loop:\n\
  %si = phi i64 [ 0, %entry ], [ %si1, %s_next ]\n\
  %s_more = icmp ult i64 %si, {s_slots}\n\
  br i1 %s_more, label %s_chk, label %ret_false\n\
s_chk:\n\
  %su_p = getelementptr inbounds [{s_slots} x i32], ptr @__zil_noheap_scope_used, i64 0, i64 %si\n\
  %su = load atomic i32, ptr %su_p acquire, align 4\n\
  %is_open = icmp eq i32 %su, 1\n\
  br i1 %is_open, label %s_chk_det, label %s_next\n\
s_chk_det:\n\
  %sc = getelementptr inbounds [{s_slots} x %__zil_async_scope], ptr @__zil_noheap_scopes, i64 0, i64 %si\n\
  %det_p = getelementptr inbounds %__zil_async_scope, ptr %sc, i32 0, i32 9\n\
  %det = load atomic i32, ptr %det_p acquire, align 4\n\
  %has_det = icmp ne i32 %det, 0\n\
  br i1 %has_det, label %s_lock, label %s_next\n\
s_lock:\n\
  call void @__zil_noheap_lock()\n\
  %su2 = load atomic i32, ptr %su_p acquire, align 4\n\
  %still_open = icmp eq i32 %su2, 1\n\
  %sb_p = getelementptr inbounds [{s_slots} x i32], ptr @__zil_noheap_scope_busy, i64 0, i64 %si\n\
  %sb = load i32, ptr %sb_p\n\
  %not_busy = icmp eq i32 %sb, 0\n\
  %can_scan = and i1 %still_open, %not_busy\n\
  br i1 %can_scan, label %scan_init, label %s_unlock_next\n\
scan_init:\n\
  %hd_p = getelementptr inbounds %__zil_async_scope, ptr %sc, i32 0, i32 0\n\
  %tl_p = getelementptr inbounds %__zil_async_scope, ptr %sc, i32 0, i32 7\n\
  %hd0 = load ptr, ptr %hd_p\n\
  br label %t_loop\n\
t_loop:\n\
  %cur = phi ptr [ %hd0, %scan_init ], [ %nxt, %t_keep ]\n\
  %prev = phi ptr [ null, %scan_init ], [ %cur, %t_keep ]\n\
  %t_has = icmp ne ptr %cur, null\n\
  br i1 %t_has, label %t_chk, label %s_unlock_next\n\
t_chk:\n\
  %nx_p = getelementptr inbounds %__zil_async_task, ptr %cur, i32 0, i32 13\n\
  %nxt = load ptr, ptr %nx_p\n\
  %q_f = getelementptr inbounds %__zil_async_task, ptr %cur, i32 0, i32 3\n\
  %q_v = load atomic i32, ptr %q_f acquire, align 4\n\
  %q_r = and i32 %q_v, 8\n\
  %recl0 = icmp ne i32 %q_r, 0\n\
  br i1 %recl0, label %t_chk_rng, label %t_keep\n\
t_chk_rng:\n\
  %cur_i = ptrtoint ptr %cur to i64\n\
  %diff = sub i64 %cur_i, %base_i\n\
  %sidx = udiv i64 %diff, {t_bytes}\n\
  %ge_lo = icmp uge i64 %sidx, %lo\n\
  %lt_hi = icmp ult i64 %sidx, %hi\n\
  %in_rng = and i1 %ge_lo, %lt_hi\n\
  br i1 %in_rng, label %t_unlink, label %t_keep\n\
t_keep:\n\
  br label %t_loop\n\
t_unlink:\n\
  %p_null = icmp eq ptr %prev, null\n\
  br i1 %p_null, label %u_hd, label %u_mid\n\
u_hd:\n\
  store ptr %nxt, ptr %hd_p\n\
  br label %u_tl\n\
u_mid:\n\
  %pnx_p = getelementptr inbounds %__zil_async_task, ptr %prev, i32 0, i32 13\n\
  store ptr %nxt, ptr %pnx_p\n\
  br label %u_tl\n\
u_tl:\n\
  %is_tl = icmp eq ptr %nxt, null\n\
  br i1 %is_tl, label %fix_tl, label %u_done\n\
fix_tl:\n\
  store ptr %prev, ptr %tl_p\n\
  br label %u_done\n\
u_done:\n\
  store ptr null, ptr %nx_p\n\
{rel_list_claim_grp}\
  call void @__zil_noheap_unlock()\n\
  call void @__zil_noheap_release_slot(ptr %cur)\n\
{rel_list_finish_grp}\
  ret i1 true\n\
s_unlock_next:\n\
  call void @__zil_noheap_unlock()\n\
  br label %s_next\n\
s_next:\n\
  %si1 = add i64 %si, 1\n\
  br label %s_loop\n\
ret_false:\n\
  ret i1 false\n\
}}\n\
define internal i1 @__zil_noheap_reclaim_group_slots() {{\n\
entry:\n\
  %r = call i1 @__zil_noheap_reclaim_range(i64 {d_slots}, i64 {t_slots})\n\
  ret i1 %r\n\
}}\n\
define internal ptr @__zil_noheap_claim_range(i64 %lo, i64 %hi, i32 %target_state) {{\n\
entry:\n\
  br label %scan\n\
scan:\n\
  %idx = phi i64 [ %lo, %entry ], [ %idx1, %next ]\n\
  %more = icmp ult i64 %idx, %hi\n\
  br i1 %more, label %try_slot, label %exhausted\n\
try_slot:\n\
  %up = getelementptr inbounds [{t_slots} x i32], ptr @__zil_noheap_task_used, i64 0, i64 %idx\n\
  %cas = cmpxchg ptr %up, i32 0, i32 %target_state acq_rel acquire\n\
  %won = extractvalue {{ i32, i1 }} %cas, 1\n\
  br i1 %won, label %ok, label %next\n\
next:\n\
  %idx1 = add i64 %idx, 1\n\
  br label %scan\n\
exhausted:\n\
  ret ptr null\n\
ok:\n\
  %slot = getelementptr inbounds [{t_slots} x [{t_bytes} x i8]], ptr @__zil_noheap_tasks, i64 0, i64 %idx, i64 0\n\
  ret ptr %slot\n\
}}\n\
define internal i1 @__zil_noheap_try_unlink_locked(ptr %sc, ptr %task) {{\n\
entry:\n\
  %no_sc = icmp eq ptr %sc, null\n\
  br i1 %no_sc, label %ret_false, label %chk_sc\n\
chk_sc:\n\
  %base_i = ptrtoint ptr @__zil_noheap_scopes to i64\n\
  %sc_i = ptrtoint ptr %sc to i64\n\
  %diff = sub i64 %sc_i, %base_i\n\
  %sz_p = getelementptr %__zil_async_scope, ptr null, i32 1\n\
  %sz = ptrtoint ptr %sz_p to i64\n\
  %idx = udiv i64 %diff, %sz\n\
  %in_rng = icmp ult i64 %idx, {s_slots}\n\
  br i1 %in_rng, label %chk_state, label %ret_false\n\
chk_state:\n\
  %su_p = getelementptr inbounds [{s_slots} x i32], ptr @__zil_noheap_scope_used, i64 0, i64 %idx\n\
  %su = load atomic i32, ptr %su_p acquire, align 4\n\
  %is_open = icmp eq i32 %su, 1\n\
  %sb_p = getelementptr inbounds [{s_slots} x i32], ptr @__zil_noheap_scope_busy, i64 0, i64 %idx\n\
  %sb = load i32, ptr %sb_p\n\
  %not_busy = icmp eq i32 %sb, 0\n\
  %can_walk = and i1 %is_open, %not_busy\n\
  br i1 %can_walk, label %walk_init, label %ret_false\n\
walk_init:\n\
  %hd_p = getelementptr inbounds %__zil_async_scope, ptr %sc, i32 0, i32 0\n\
  %tl_p = getelementptr inbounds %__zil_async_scope, ptr %sc, i32 0, i32 7\n\
  %hd0 = load ptr, ptr %hd_p\n\
  br label %walk_loop\n\
walk_loop:\n\
  %cur = phi ptr [ %hd0, %walk_init ], [ %nxt, %walk_next ]\n\
  %prev = phi ptr [ null, %walk_init ], [ %cur, %walk_next ]\n\
  %has = icmp ne ptr %cur, null\n\
  br i1 %has, label %walk_chk, label %ret_false\n\
walk_chk:\n\
  %nx_p = getelementptr inbounds %__zil_async_task, ptr %cur, i32 0, i32 13\n\
  %nxt = load ptr, ptr %nx_p\n\
  %hit = icmp eq ptr %cur, %task\n\
  br i1 %hit, label %unlink, label %walk_next\n\
walk_next:\n\
  br label %walk_loop\n\
unlink:\n\
  %p_null = icmp eq ptr %prev, null\n\
  br i1 %p_null, label %u_hd, label %u_mid\n\
u_hd:\n\
  store ptr %nxt, ptr %hd_p\n\
  br label %u_tl\n\
u_mid:\n\
  %pnx_p = getelementptr inbounds %__zil_async_task, ptr %prev, i32 0, i32 13\n\
  store ptr %nxt, ptr %pnx_p\n\
  br label %u_tl\n\
u_tl:\n\
  %is_tl = icmp eq ptr %nxt, null\n\
  br i1 %is_tl, label %fix_tl, label %u_done\n\
fix_tl:\n\
  store ptr %prev, ptr %tl_p\n\
  br label %u_done\n\
u_done:\n\
  store ptr null, ptr %nx_p\n\
  ret i1 true\n\
ret_false:\n\
  ret i1 false\n\
}}\n\
define internal ptr @__zil_noheap_try_reserve_range(i64 %lo, i64 %hi) {{\n\
entry:\n\
  br label %try_claim\n\
try_claim:\n\
  %slot = call ptr @__zil_noheap_claim_range(i64 %lo, i64 %hi, i32 2)\n\
  %got = icmp ne ptr %slot, null\n\
  br i1 %got, label %ret_ok, label %try_reclaim\n\
try_reclaim:\n\
  %freed = call i1 @__zil_noheap_reclaim_range(i64 %lo, i64 %hi)\n\
  br i1 %freed, label %try_claim, label %ret_null\n\
ret_ok:\n\
{clear_slot_grp}\
  ret ptr %slot\n\
ret_null:\n\
  ret ptr null\n\
}}\n\
define internal ptr @__zil_noheap_try_reserve_slot() {{\n\
entry:\n\
  %slot = call ptr @__zil_noheap_try_reserve_range(i64 0, i64 {d_slots})\n\
  ret ptr %slot\n\
}}\n\
define internal ptr @__zil_noheap_try_reserve_group_slot() {{\n\
entry:\n\
  %slot = call ptr @__zil_noheap_try_reserve_range(i64 {d_slots}, i64 {t_slots})\n\
  ret ptr %slot\n\
}}\n\
define internal void @__zil_noheap_scope_mark_draining(ptr %scope) {{\n\
entry:\n\
  %is_null = icmp eq ptr %scope, null\n\
  br i1 %is_null, label %done, label %chk\n\
chk:\n\
  %base_i = ptrtoint ptr @__zil_noheap_scopes to i64\n\
  %sc_i = ptrtoint ptr %scope to i64\n\
  %diff = sub i64 %sc_i, %base_i\n\
  %sz_p = getelementptr %__zil_async_scope, ptr null, i32 1\n\
  %sz = ptrtoint ptr %sz_p to i64\n\
  %idx = udiv i64 %diff, %sz\n\
  %ok = icmp ult i64 %idx, {s_slots}\n\
  br i1 %ok, label %mark, label %done\n\
mark:\n\
  call void @__zil_noheap_lock()\n\
  %up = getelementptr inbounds [{s_slots} x i32], ptr @__zil_noheap_scope_used, i64 0, i64 %idx\n\
  %cur = load atomic i32, ptr %up acquire, align 4\n\
  %was_open = icmp eq i32 %cur, 1\n\
  br i1 %was_open, label %set_drain, label %unlock\n\
set_drain:\n\
  store atomic i32 2, ptr %up release, align 4\n\
  br label %unlock\n\
unlock:\n\
  call void @__zil_noheap_unlock()\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n\
define {linkage}ptr @__zil_async_scope_new() {{\n\
entry:\n\
  br label %scan\n\
scan:\n\
  %idx = phi i64 [ 0, %entry ], [ %idx1, %next ]\n\
  %more = icmp ult i64 %idx, {s_slots}\n\
  br i1 %more, label %try_slot, label %fail\n\
try_slot:\n\
  %up = getelementptr inbounds [{s_slots} x i32], ptr @__zil_noheap_scope_used, i64 0, i64 %idx\n\
  %cas = cmpxchg ptr %up, i32 0, i32 3 acq_rel acquire\n\
  %won = extractvalue {{ i32, i1 }} %cas, 1\n\
  br i1 %won, label %ok, label %next\n\
next:\n\
  %idx1 = add i64 %idx, 1\n\
  br label %scan\n\
fail:\n\
  call void @abort()\n\
  unreachable\n\
ok:\n\
  %s = getelementptr inbounds [{s_slots} x %__zil_async_scope], ptr @__zil_noheap_scopes, i64 0, i64 %idx\n\
  %sz_p = getelementptr %__zil_async_scope, ptr null, i32 1\n\
  %sz = ptrtoint ptr %sz_p to i64\n\
  %words = lshr i64 %sz, 3\n\
  br label %zloop\n\
zloop:\n\
  %wi = phi i64 [ 0, %ok ], [ %wi1, %zbody ]\n\
  %wmore = icmp ult i64 %wi, %words\n\
  br i1 %wmore, label %zbody, label %zdone\n\
zbody:\n\
  %ws = getelementptr inbounds i64, ptr %s, i64 %wi\n\
  store i64 0, ptr %ws\n\
  %wi1 = add i64 %wi, 1\n\
  br label %zloop\n\
zdone:\n\
  store atomic i32 1, ptr %up release, align 4\n\
  ret ptr %s\n\
}}\n\
define {linkage}ptr @__zil_async_scope_alloc(ptr %scope, i64 %bytes) {{\n\
entry:\n\
  %b0 = add i64 %bytes, 15\n\
  %aligned0 = and i64 %b0, -16\n\
  %is0 = icmp eq i64 %aligned0, 0\n\
  %aligned = select i1 %is0, i64 16, i64 %aligned0\n\
  %too_big = icmp ugt i64 %aligned, {t_bytes}\n\
  br i1 %too_big, label %fail_size, label %do_claim\n\
fail_size:\n\
  call void @abort()\n\
  unreachable\n\
do_claim:\n\
  %slot = call ptr @__zil_noheap_claim_range(i64 0, i64 {d_slots}, i32 1)\n\
  %got = icmp ne ptr %slot, null\n\
  br i1 %got, label %ok, label %exhausted\n\
exhausted:\n\
  ret ptr null\n\
ok:\n\
  call void @__zil_noheap_zero_slot(ptr %slot, i64 %aligned)\n\
  ret ptr %slot\n\
}}\n\
define {linkage}ptr @__zil_async_scope_alloc_task(ptr %scope, i64 %bytes) {{\n\
entry:\n\
  %b0 = add i64 %bytes, 15\n\
  %aligned0 = and i64 %b0, -16\n\
  %is0 = icmp eq i64 %aligned0, 0\n\
  %aligned = select i1 %is0, i64 16, i64 %aligned0\n\
  %too_big = icmp ugt i64 %aligned, {t_bytes}\n\
  br i1 %too_big, label %noheap_oom, label %try_alloc\n\
try_alloc:\n\
  %fresh = call ptr @__zil_noheap_claim_range(i64 0, i64 {d_slots}, i32 1)\n\
  %got_fresh = icmp ne ptr %fresh, null\n\
  br i1 %got_fresh, label %fresh_ok, label %try_reclaim\n\
try_reclaim:\n\
  %freed = call i1 @__zil_noheap_reclaim_range(i64 0, i64 {d_slots})\n\
  br i1 %freed, label %try_alloc, label %noheap_oom\n\
noheap_oom:\n\
  call void @abort()\n\
  unreachable\n\
fresh_ok:\n\
  call void @__zil_noheap_zero_slot(ptr %fresh, i64 %aligned)\n\
  %fcap_p = getelementptr inbounds %__zil_async_task, ptr %fresh, i32 0, i32 7\n\
  store i64 {t_bytes}, ptr %fcap_p\n\
  ret ptr %fresh\n\
}}\n\
define {linkage}ptr @__zil_async_scope_alloc_task_reserved(ptr %scope, ptr %res, i64 %bytes) {{\n\
entry:\n\
  %b0 = add i64 %bytes, 15\n\
  %aligned0 = and i64 %b0, -16\n\
  %is0 = icmp eq i64 %aligned0, 0\n\
  %aligned = select i1 %is0, i64 16, i64 %aligned0\n\
  %too_big = icmp ugt i64 %aligned, {t_bytes}\n\
  br i1 %too_big, label %noheap_oom, label %chk_slot\n\
chk_slot:\n\
  %is_slot = call i1 @__zil_noheap_is_task_slot(ptr %res)\n\
  br i1 %is_slot, label %use_reserved, label %noheap_oom\n\
use_reserved:\n\
{save_res_grp}\
  call void @__zil_noheap_zero_slot(ptr %res, i64 %aligned)\n\
{restore_res_grp}\
  %base_i = ptrtoint ptr @__zil_noheap_tasks to i64\n\
  %res_i = ptrtoint ptr %res to i64\n\
  %diff = sub i64 %res_i, %base_i\n\
  %idx = udiv i64 %diff, {t_bytes}\n\
  %up = getelementptr inbounds [{t_slots} x i32], ptr @__zil_noheap_task_used, i64 0, i64 %idx\n\
  store atomic i32 1, ptr %up release, align 4\n\
  %rcap_p = getelementptr inbounds %__zil_async_task, ptr %res, i32 0, i32 7\n\
  store i64 {t_bytes}, ptr %rcap_p\n\
  ret ptr %res\n\
noheap_oom:\n\
  call void @abort()\n\
  unreachable\n\
}}\n\
define internal void @__zil_noheap_release_task_list(ptr %head) {{\n\
entry:\n\
  br label %loop\n\
loop:\n\
  %cur = phi ptr [ %head, %entry ], [ %nx, %step ]\n\
  %end = icmp eq ptr %cur, null\n\
  br i1 %end, label %done, label %step\n\
step:\n\
  %nx_p = getelementptr inbounds %__zil_async_task, ptr %cur, i32 0, i32 13\n\
  %nx = load ptr, ptr %nx_p\n\
  call void @__zil_async_task_drop_result(ptr %cur)\n\
{rel_list_claim_grp}\
  call void @__zil_noheap_release_slot(ptr %cur)\n\
{rel_list_finish_grp}\
  br label %loop\n\
done:\n\
  ret void\n\
}}\n\
define internal void @__zil_async_scope_free_slabs(ptr %scope) {{\n\
entry:\n\
  call void @__zil_noheap_lock()\n\
  %hd_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 0\n\
  %tl_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 7\n\
  %rh_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 8\n\
  %hd0 = load ptr, ptr %hd_p\n\
  %rh0 = load ptr, ptr %rh_p\n\
  store ptr null, ptr %hd_p\n\
  store ptr null, ptr %tl_p\n\
  store ptr null, ptr %rh_p\n\
  call void @__zil_noheap_unlock()\n\
  call void @__zil_noheap_release_task_list(ptr %hd0)\n\
  call void @__zil_noheap_release_task_list(ptr %rh0)\n\
  ret void\n\
}}\n\
define {linkage}void @__zil_async_scope_drop(ptr %scope) {{\n\
entry:\n\
  %is_null = icmp eq ptr %scope, null\n\
  br i1 %is_null, label %done, label %do_free\n\
do_free:\n\
  %base_i = ptrtoint ptr @__zil_noheap_scopes to i64\n\
  %sc_i = ptrtoint ptr %scope to i64\n\
  %diff = sub i64 %sc_i, %base_i\n\
  %sz_p = getelementptr %__zil_async_scope, ptr null, i32 1\n\
  %sz = ptrtoint ptr %sz_p to i64\n\
  %idx = udiv i64 %diff, %sz\n\
  %ok = icmp ult i64 %idx, {s_slots}\n\
  br i1 %ok, label %mark_closing, label %free_only\n\
mark_closing:\n\
  call void @__zil_noheap_lock()\n\
  %up = getelementptr inbounds [{s_slots} x i32], ptr @__zil_noheap_scope_used, i64 0, i64 %idx\n\
  store atomic i32 2, ptr %up release, align 4\n\
  call void @__zil_noheap_unlock()\n\
  call void @__zil_async_scope_free_slabs(ptr %scope)\n\
  store atomic i32 0, ptr %up release, align 4\n\
  br label %done\n\
free_only:\n\
  call void @__zil_async_scope_free_slabs(ptr %scope)\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n"
        );
    } else {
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
  %ns_p = getelementptr inbounds %__zil_async_scope, ptr %s, i32 0, i32 6\n\
  store i64 4096, ptr %ns_p\n\
  ret ptr %s\n\
}}\n\
define {linkage}ptr @__zil_async_scope_alloc(ptr %scope, i64 %bytes) {{\n\
entry:\n\
  %b0 = add i64 %bytes, 15\n\
  %aligned0 = and i64 %b0, -16\n\
  %is0 = icmp eq i64 %aligned0, 0\n\
  %aligned = select i1 %is0, i64 16, i64 %aligned0\n\
  %cur_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 4\n\
  %end_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 5\n\
  %cur = load ptr, ptr %cur_p\n\
  %end = load ptr, ptr %end_p\n\
  %cur_i = ptrtoint ptr %cur to i64\n\
  %end_i = ptrtoint ptr %end to i64\n\
  %rem = sub i64 %end_i, %cur_i\n\
  %has_cur = icmp ne ptr %cur, null\n\
  %fits = icmp uge i64 %rem, %aligned\n\
  %fast_ok = and i1 %has_cur, %fits\n\
  br i1 %fast_ok, label %fast, label %slow\n\
fast:\n\
  %next = getelementptr inbounds i8, ptr %cur, i64 %aligned\n\
  store ptr %next, ptr %cur_p\n\
  ret ptr %cur\n\
slow:\n\
  %ns_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 6\n\
  %ns0 = load i64, ptr %ns_p\n\
  %need = add i64 %aligned, 16\n\
  %use_need = icmp ugt i64 %need, %ns0\n\
  %slab_sz = select i1 %use_need, i64 %need, i64 %ns0\n\
  %slab = call ptr @calloc(i64 1, i64 %slab_sz)\n\
  %oom = icmp eq ptr %slab, null\n\
  br i1 %oom, label %fail, label %link\n\
fail:\n\
  call void @abort()\n\
  unreachable\n\
link:\n\
  %sh_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 3\n\
  %old_sh = load ptr, ptr %sh_p\n\
  store ptr %old_sh, ptr %slab\n\
  store ptr %slab, ptr %sh_p\n\
  %res = getelementptr inbounds i8, ptr %slab, i64 16\n\
  %new_cur = getelementptr inbounds i8, ptr %res, i64 %aligned\n\
  %new_end = getelementptr inbounds i8, ptr %slab, i64 %slab_sz\n\
  store ptr %new_cur, ptr %cur_p\n\
  store ptr %new_end, ptr %end_p\n\
  %ns_dbl = shl i64 %slab_sz, 1\n\
  %cap_hit = icmp ugt i64 %ns_dbl, 65536\n\
  %ns_next = select i1 %cap_hit, i64 65536, i64 %ns_dbl\n\
  store i64 %ns_next, ptr %ns_p\n\
  ret ptr %res\n\
}}\n\
define internal ptr @__zil_host_try_pop_recycled(ptr %rh_p, i64 %aligned) {{\n\
entry:\n\
  %rh0 = load ptr, ptr %rh_p\n\
  %is_empty = icmp eq ptr %rh0, null\n\
  br i1 %is_empty, label %ret_null, label %scan_init\n\
scan_init:\n\
  %max_cap = shl i64 %aligned, 1\n\
  br label %rec_loop\n\
rec_loop:\n\
  %rcur = phi ptr [ %rh0, %scan_init ], [ %rnxt, %rec_step ]\n\
  %rprev = phi ptr [ null, %scan_init ], [ %rcur, %rec_step ]\n\
  %best = phi ptr [ null, %scan_init ], [ %best_next, %rec_step ]\n\
  %best_prev = phi ptr [ null, %scan_init ], [ %best_prev_next, %rec_step ]\n\
  %best_cap = phi i64 [ -1, %scan_init ], [ %best_cap_next, %rec_step ]\n\
  %r_has = icmp ne ptr %rcur, null\n\
  br i1 %r_has, label %rec_chk, label %chk_best\n\
rec_chk:\n\
  %rnx_p = getelementptr inbounds %__zil_async_task, ptr %rcur, i32 0, i32 13\n\
  %rnxt = load ptr, ptr %rnx_p\n\
  %rcap_p = getelementptr inbounds %__zil_async_task, ptr %rcur, i32 0, i32 7\n\
  %rcap = load i64, ptr %rcap_p\n\
  %r_ge = icmp uge i64 %rcap, %aligned\n\
  %r_le = icmp ule i64 %rcap, %max_cap\n\
  %r_fit = and i1 %r_ge, %r_le\n\
  br i1 %r_fit, label %rec_hit, label %chk_better\n\
chk_better:\n\
  %smaller = icmp ult i64 %rcap, %best_cap\n\
  %take_best = and i1 %r_ge, %smaller\n\
  %best_next = select i1 %take_best, ptr %rcur, ptr %best\n\
  %best_prev_next = select i1 %take_best, ptr %rprev, ptr %best_prev\n\
  %best_cap_next = select i1 %take_best, i64 %rcap, i64 %best_cap\n\
  br label %rec_step\n\
rec_step:\n\
  br label %rec_loop\n\
chk_best:\n\
  %has_best = icmp ne ptr %best, null\n\
  br i1 %has_best, label %use_best, label %ret_null\n\
use_best:\n\
  %bnx_p = getelementptr inbounds %__zil_async_task, ptr %best, i32 0, i32 13\n\
  %bnxt = load ptr, ptr %bnx_p\n\
  br label %unlink_hit\n\
rec_hit:\n\
  br label %unlink_hit\n\
unlink_hit:\n\
  %hit = phi ptr [ %rcur, %rec_hit ], [ %best, %use_best ]\n\
  %hit_prev = phi ptr [ %rprev, %rec_hit ], [ %best_prev, %use_best ]\n\
  %hit_nxt = phi ptr [ %rnxt, %rec_hit ], [ %bnxt, %use_best ]\n\
  %hit_cap = phi i64 [ %rcap, %rec_hit ], [ %best_cap, %use_best ]\n\
  %hp_null = icmp eq ptr %hit_prev, null\n\
  br i1 %hp_null, label %pop_hd, label %pop_mid\n\
pop_hd:\n\
  store ptr %hit_nxt, ptr %rh_p\n\
  br label %zero_init\n\
pop_mid:\n\
  %hpnx_p = getelementptr inbounds %__zil_async_task, ptr %hit_prev, i32 0, i32 13\n\
  store ptr %hit_nxt, ptr %hpnx_p\n\
  br label %zero_init\n\
zero_init:\n\
  %words = lshr i64 %aligned, 3\n\
  br label %zero_loop\n\
zero_loop:\n\
  %wi = phi i64 [ 0, %zero_init ], [ %wi1, %zero_body ]\n\
  %wmore = icmp ult i64 %wi, %words\n\
  br i1 %wmore, label %zero_body, label %zero_done\n\
zero_body:\n\
  %wslot = getelementptr inbounds i64, ptr %hit, i64 %wi\n\
  store i64 0, ptr %wslot\n\
  %wi1 = add i64 %wi, 1\n\
  br label %zero_loop\n\
zero_done:\n\
  %hcap_p = getelementptr inbounds %__zil_async_task, ptr %hit, i32 0, i32 7\n\
  store i64 %hit_cap, ptr %hcap_p\n\
  ret ptr %hit\n\
ret_null:\n\
  ret ptr null\n\
}}\n\
define {linkage}ptr @__zil_async_scope_alloc_task(ptr %scope, i64 %bytes) {{\n\
entry:\n\
  %b0 = add i64 %bytes, 15\n\
  %aligned0 = and i64 %b0, -16\n\
  %is0 = icmp eq i64 %aligned0, 0\n\
  %aligned = select i1 %is0, i64 16, i64 %aligned0\n\
  %rh_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 8\n\
  %rh0 = load ptr, ptr %rh_p\n\
  %has_rh = icmp ne ptr %rh0, null\n\
  br i1 %has_rh, label %try_rec, label %chk_hint\n\
try_rec:\n\
  %fast_rec = call ptr @__zil_host_try_pop_recycled(ptr %rh_p, i64 %aligned)\n\
  %got_fast = icmp ne ptr %fast_rec, null\n\
  br i1 %got_fast, label %ret_fast, label %chk_hint\n\
ret_fast:\n\
  ret ptr %fast_rec\n\
chk_hint:\n\
  %det_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 9\n\
  %det0 = load atomic i32, ptr %det_p acquire, align 4\n\
  %has_det0 = icmp ne i32 %det0, 0\n\
  br i1 %has_det0, label %claim_hint, label %alloc_fresh\n\
claim_hint:\n\
  %det_old = atomicrmw xchg ptr %det_p, i32 0 seq_cst, align 4\n\
  %has_det = icmp ne i32 %det_old, 0\n\
  br i1 %has_det, label %sweep_init, label %alloc_fresh\n\
sweep_init:\n\
  %hd_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 0\n\
  %tl_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 7\n\
  %hd0 = load ptr, ptr %hd_p\n\
  br label %sweep_loop\n\
sweep_loop:\n\
  %scur = phi ptr [ %hd0, %sweep_init ], [ %snxt, %sweep_next ]\n\
  %sprev = phi ptr [ null, %sweep_init ], [ %sprev_next, %sweep_next ]\n\
  %keep_hint = phi i1 [ false, %sweep_init ], [ %keep_hint_next, %sweep_next ]\n\
  %s_has = icmp ne ptr %scur, null\n\
  br i1 %s_has, label %sweep_chk, label %sweep_done\n\
sweep_chk:\n\
  %snx_p = getelementptr inbounds %__zil_async_task, ptr %scur, i32 0, i32 13\n\
  %snxt = load ptr, ptr %snx_p\n\
  %shd_p = getelementptr inbounds %__zil_async_task, ptr %scur, i32 0, i32 4\n\
  %shd = load atomic i32, ptr %shd_p acquire, align 4\n\
  %sq_p = getelementptr inbounds %__zil_async_task, ptr %scur, i32 0, i32 3\n\
  %sq = load atomic i32, ptr %sq_p acquire, align 4\n\
  %sq_r = and i32 %sq, 8\n\
  %can_recl = icmp ne i32 %sq_r, 0\n\
  br i1 %can_recl, label %sweep_unlink, label %sweep_keep\n\
sweep_unlink:\n\
  %p_is_null = icmp eq ptr %sprev, null\n\
  br i1 %p_is_null, label %unlink_hd, label %unlink_mid\n\
unlink_hd:\n\
  store ptr %snxt, ptr %hd_p\n\
  br label %chk_unlink_tl\n\
unlink_mid:\n\
  %pnx_p = getelementptr inbounds %__zil_async_task, ptr %sprev, i32 0, i32 13\n\
  store ptr %snxt, ptr %pnx_p\n\
  br label %chk_unlink_tl\n\
chk_unlink_tl:\n\
  %is_tl = icmp eq ptr %snxt, null\n\
  br i1 %is_tl, label %fix_tl, label %push_rec\n\
fix_tl:\n\
  store ptr %sprev, ptr %tl_p\n\
  br label %push_rec\n\
push_rec:\n\
  %old_rh = load ptr, ptr %rh_p\n\
  store ptr %old_rh, ptr %snx_p\n\
  store ptr %scur, ptr %rh_p\n\
  br label %sweep_next\n\
sweep_keep:\n\
  %still_det = icmp ne i32 %shd, 0\n\
  %kh_upd = or i1 %keep_hint, %still_det\n\
  br label %sweep_next\n\
sweep_next:\n\
  %sprev_next = phi ptr [ %sprev, %push_rec ], [ %scur, %sweep_keep ]\n\
  %keep_hint_next = phi i1 [ %keep_hint, %push_rec ], [ %kh_upd, %sweep_keep ]\n\
  br label %sweep_loop\n\
sweep_done:\n\
  br i1 %keep_hint, label %restore_hint, label %retry_rec\n\
restore_hint:\n\
  store atomic i32 1, ptr %det_p release, align 4\n\
  br label %retry_rec\n\
retry_rec:\n\
  %after_rec = call ptr @__zil_host_try_pop_recycled(ptr %rh_p, i64 %aligned)\n\
  %got_after = icmp ne ptr %after_rec, null\n\
  br i1 %got_after, label %ret_after, label %alloc_fresh\n\
ret_after:\n\
  ret ptr %after_rec\n\
alloc_fresh:\n\
  %fresh = call ptr @__zil_async_scope_alloc(ptr %scope, i64 %aligned)\n\
  %fcap_p = getelementptr inbounds %__zil_async_task, ptr %fresh, i32 0, i32 7\n\
  store i64 %aligned, ptr %fcap_p\n\
  ret ptr %fresh\n\
}}\n"
        );
        if uses_bounded_async {
            let _ = write!(
                out,
                "define {linkage}ptr @__zil_async_scope_alloc_task_reserved(ptr %scope, ptr %res, i64 %bytes) {{\n\
entry:\n\
  %t = call ptr @__zil_async_scope_alloc_task(ptr %scope, i64 %bytes)\n\
  ret ptr %t\n\
}}\n"
            );
        }
        let _ = write!(
            out,
            "define internal void @__zil_async_scope_free_slabs(ptr %scope) {{\n\
entry:\n\
  %sh_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 3\n\
  %sh0 = load ptr, ptr %sh_p\n\
  br label %loop\n\
loop:\n\
  %cur = phi ptr [ %sh0, %entry ], [ %nx, %step ]\n\
  %end = icmp eq ptr %cur, null\n\
  br i1 %end, label %done, label %step\n\
step:\n\
  %nx = load ptr, ptr %cur\n\
  call void @free(ptr %cur)\n\
  br label %loop\n\
done:\n\
  store ptr null, ptr %sh_p\n\
  %cur_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 4\n\
  %end_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 5\n\
  store ptr null, ptr %cur_p\n\
  store ptr null, ptr %end_p\n\
  ret void\n\
}}\n\
define {linkage}void @__zil_async_scope_drop(ptr %scope) {{\n\
entry:\n\
  %is_null = icmp eq ptr %scope, null\n\
  br i1 %is_null, label %done, label %do_free\n\
do_free:\n\
  call void @__zil_async_scope_free_slabs(ptr %scope)\n\
  call void @free(ptr %scope)\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n"
        );
    }

    // 2. `@__zil_async_task_finish(ptr %task, i32 %pst)`
    // Waiter-bit elision: skips `wake_addr` and `scope->done_epoch` writes
    // completely when no waiter is parked (zero cross-core contention on scope).
    // Two-token `q_p` lifecycle handoff with `@__zil_async_task_drop_handle`:
    // - `task_finish` releases the `EXEC` token (`QUIESCED = 1` under noheap lock;
    //   `EXEC_CLOSING = 16` then a single final `QUIESCED = 1` or
    //   `QUIESCED | RECLAIMABLE = 9` atomic in host mode — ensuring the worker
    //   never accesses `%task` again once `QUIESCED` becomes visible to `scope_drain`).
    // - `task_drop_handle` releases the `HANDLE` token (`HANDLE_RELEASED = 4`).
    // - Only the unique LAST-OUT token holder tears down group capacity & marks
    //   `RECLAIMABLE = 8` (or unlinks & frees the physical slot immediately in
    //   no-heap mode). Neither thread ever touches `%task` after releasing its
    //   token unless it won the teardown race, making stale-handle ABA and
    //   post-quiesce use-after-free impossible.
    let mark_q_ir = if no_heap.is_some() {
        let claim_ir = if uses_bounded_async {
            "  %grp_fin = call ptr @__zil_async_task_claim_group(ptr %task)\n"
        } else {
            ""
        };
        let finish_grp_ir = if uses_bounded_async {
            "  call void @__zil_async_group_finish_release(ptr %grp_fin)\n"
        } else {
            ""
        };
        format!(
            "mark_q:\n\
  call void @__zil_noheap_lock()\n\
  %prev_q = atomicrmw or ptr %q_p, i32 1 seq_cst, align 4\n\
  %h_rel = and i32 %prev_q, 4\n\
  %both_done = icmp ne i32 %h_rel, 0\n\
  br i1 %both_done, label %mq_teardown, label %mq_unlock\n\
mq_teardown:\n\
  %unl_d = call i1 @__zil_noheap_try_unlink_locked(ptr %sc, ptr %task)\n\
  br i1 %unl_d, label %mq_det_free, label %mq_det_defer\n\
mq_det_free:\n\
{claim_ir}\
  call void @__zil_noheap_release_slot(ptr %task)\n\
{finish_grp_ir}\
  br label %mq_unlock\n\
mq_det_defer:\n\
  %__r_bit = atomicrmw or ptr %q_p, i32 8 seq_cst, align 4\n\
  br label %mq_unlock\n\
mq_unlock:\n\
  call void @__zil_noheap_unlock()\n\
  %qw = and i32 %prev_q, 2\n\
  %need_w_q = icmp ne i32 %qw, 0\n\
  br i1 %need_w_q, label %wake_q, label %done\n"
        )
    } else {
        let host_rel_grp = if uses_bounded_async {
            "  call void @__zil_async_task_release_group(ptr %task)\n"
        } else {
            ""
        };
        format!(
            "mark_q:\n\
  %prev_ec = atomicrmw or ptr %q_p, i32 16 seq_cst, align 4\n\
  %h_rel = and i32 %prev_ec, 4\n\
  %both_done = icmp ne i32 %h_rel, 0\n\
  br i1 %both_done, label %mq_rel_both, label %mq_pub_only\n\
mq_rel_both:\n\
{host_rel_grp}\
  %prev_q_b = atomicrmw or ptr %q_p, i32 9 seq_cst, align 4\n\
  br label %mq_chk_wake\n\
mq_pub_only:\n\
  %prev_q_o = atomicrmw or ptr %q_p, i32 1 seq_cst, align 4\n\
  br label %mq_chk_wake\n\
mq_chk_wake:\n\
  %prev_q = phi i32 [ %prev_q_b, %mq_rel_both ], [ %prev_q_o, %mq_pub_only ]\n\
  %qw = and i32 %prev_q, 2\n\
  %need_w_q = icmp ne i32 %qw, 0\n\
  br i1 %need_w_q, label %wake_q, label %done\n"
        )
    };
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
  %w_fin_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 15\n\
  call void @__zil_async_waker_wait_quiesce(ptr %w_fin_p)\n\
{pending_ir}\
  %sc_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 14\n\
  %sc = load ptr, ptr %sc_p\n\
  %st_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 0\n\
  %q_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 3\n\
  %is_ready = icmp eq i32 %pst, 0\n\
  %final_st = select i1 %is_ready, i32 1, i32 2\n\
  %prev_st = atomicrmw or ptr %st_p, i32 %final_st seq_cst, align 4\n\
  %hd_p_fin = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 4\n\
  %hd_fin = load atomic i32, ptr %hd_p_fin seq_cst, align 4\n\
  %fin_det = icmp ne i32 %hd_fin, 0\n\
  br i1 %fin_det, label %fin_drop_res, label %chk_w_st\n\
fin_drop_res:\n\
  call void @__zil_async_task_drop_result(ptr %task)\n\
  br label %chk_w_st\n\
chk_w_st:\n\
  %st_w = and i32 %prev_st, 4\n\
  %need_w_st = icmp ne i32 %st_w, 0\n\
  br i1 %need_w_st, label %wake_st, label %chk_sc\n\
wake_st:\n\
  call void @__zil_async_wake_addr(ptr %st_p, i1 true)\n\
  br label %chk_sc\n\
chk_sc:\n\
  %has_sc = icmp ne ptr %sc, null\n\
  br i1 %has_sc, label %chk_sc_w, label %mark_q\n\
chk_sc_w:\n\
  %sw_p = getelementptr inbounds %__zil_async_scope, ptr %sc, i32 0, i32 2\n\
  %sw = load atomic i32, ptr %sw_p acquire, align 4\n\
  %has_sw = icmp ne i32 %sw, 0\n\
  br i1 %has_sw, label %wake_sc, label %mark_q\n\
wake_sc:\n\
  %ep_p = getelementptr inbounds %__zil_async_scope, ptr %sc, i32 0, i32 1\n\
  %__ep = atomicrmw add ptr %ep_p, i32 1 acq_rel, align 4\n\
  call void @__zil_async_wake_addr(ptr %ep_p, i1 true)\n\
  br label %mark_q\n\
{mark_q_ir}\
wake_q:\n\
  call void @__zil_async_wake_addr(ptr %q_p, i1 true)\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n"
    );

    // 3. `@__zil_async_task_spawn_impl` & `@__zil_async_task_spawn`
    let grp_store = if uses_bounded_async {
        "  %grp_p = getelementptr inbounds %__zil_async_task, ptr %task_mem, i32 0, i32 16\n\
  store ptr %grp, ptr %grp_p\n"
    } else {
        ""
    };
    let spawn_sig = if uses_bounded_async {
        "define internal ptr @__zil_async_task_spawn_impl(ptr %scope, ptr %grp, ptr %task_mem, i32 %pinned, ptr %frame, ptr %poll_fn, ptr %drop_fn, ptr %res_ptr, ptr %res_drop_fn)"
    } else {
        "define internal ptr @__zil_async_task_spawn_impl(ptr %scope, ptr %task_mem, i32 %pinned, ptr %frame, ptr %poll_fn, ptr %drop_fn, ptr %res_ptr, ptr %res_drop_fn)"
    };
    let spawn_fwd = if uses_bounded_async {
        "  %t = call ptr @__zil_async_task_spawn_impl(ptr %scope, ptr null, ptr %task_mem, i32 %pinned, ptr %frame, ptr %poll_fn, ptr %drop_fn, ptr %res_ptr, ptr %res_drop_fn)\n"
    } else {
        "  %t = call ptr @__zil_async_task_spawn_impl(ptr %scope, ptr %task_mem, i32 %pinned, ptr %frame, ptr %poll_fn, ptr %drop_fn, ptr %res_ptr, ptr %res_drop_fn)\n"
    };
    let noheap_link_lock = if no_heap.is_some() {
        "  call void @__zil_noheap_lock()\n"
    } else {
        ""
    };
    let noheap_link_unlock = if no_heap.is_some() {
        "  call void @__zil_noheap_unlock()\n"
    } else {
        ""
    };
    let noheap_walk_enter = if no_heap.is_some() {
        "  call void @__zil_noheap_scope_walk_enter(ptr %scope)\n"
    } else {
        ""
    };
    let noheap_walk_exit = if no_heap.is_some() {
        "  call void @__zil_noheap_scope_walk_exit(ptr %scope)\n"
    } else {
        ""
    };
    let _ = write!(
        out,
        "{spawn_sig} {{\n\
entry:\n\
  %cur_se = call ptr @__zil_serial_exec_cur()\n\
  %is_se = icmp ne ptr %cur_se, null\n\
  %eff_pin = select i1 %is_se, i32 3, i32 %pinned\n\
  %pin_p = getelementptr inbounds %__zil_async_task, ptr %task_mem, i32 0, i32 2\n\
  store i32 %eff_pin, ptr %pin_p\n\
  %fr_p = getelementptr inbounds %__zil_async_task, ptr %task_mem, i32 0, i32 8\n\
  store ptr %frame, ptr %fr_p\n\
  %pf_p = getelementptr inbounds %__zil_async_task, ptr %task_mem, i32 0, i32 9\n\
  store ptr %poll_fn, ptr %pf_p\n\
  %df_p = getelementptr inbounds %__zil_async_task, ptr %task_mem, i32 0, i32 10\n\
  store ptr %drop_fn, ptr %df_p\n\
  %rp_p = getelementptr inbounds %__zil_async_task, ptr %task_mem, i32 0, i32 11\n\
  store ptr %res_ptr, ptr %rp_p\n\
  %rd_p = getelementptr inbounds %__zil_async_task, ptr %task_mem, i32 0, i32 12\n\
  store ptr %res_drop_fn, ptr %rd_p\n\
{grp_store}\
  %w_p = getelementptr inbounds %__zil_async_task, ptr %task_mem, i32 0, i32 15\n\
  %wst_p = getelementptr inbounds %__zil_waker, ptr %w_p, i32 0, i32 0\n\
  %wk_p = getelementptr inbounds %__zil_waker, ptr %w_p, i32 0, i32 1\n\
  %wt_p = getelementptr inbounds %__zil_waker, ptr %w_p, i32 0, i32 2\n\
  %wo_p = getelementptr inbounds %__zil_waker, ptr %w_p, i32 0, i32 3\n\
  %wsc_p = getelementptr inbounds %__zil_waker, ptr %w_p, i32 0, i32 5\n\
  %wif_p = getelementptr inbounds %__zil_waker, ptr %w_p, i32 0, i32 6\n\
  store atomic i32 2, ptr %wst_p release, align 4\n\
  store i32 %eff_pin, ptr %wk_p\n\
  store ptr %task_mem, ptr %wt_p\n\
  store ptr %scope, ptr %wsc_p\n\
  store atomic i32 0, ptr %wif_p release, align 4\n\
  %nx_p = getelementptr inbounds %__zil_async_task, ptr %task_mem, i32 0, i32 13\n\
  store ptr null, ptr %nx_p\n\
  %sc_p = getelementptr inbounds %__zil_async_task, ptr %task_mem, i32 0, i32 14\n\
  store ptr %scope, ptr %sc_p\n\
{noheap_link_lock}\
  %hd_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 0\n\
  %tl_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 7\n\
  %old_tl = load ptr, ptr %tl_p\n\
  %tl_null = icmp eq ptr %old_tl, null\n\
  br i1 %tl_null, label %link_first, label %link_tail\n\
link_first:\n\
  store ptr %task_mem, ptr %hd_p\n\
  store ptr %task_mem, ptr %tl_p\n\
  br label %after_link\n\
link_tail:\n\
  %ot_nx = getelementptr inbounds %__zil_async_task, ptr %old_tl, i32 0, i32 13\n\
  store ptr %task_mem, ptr %ot_nx\n\
  store ptr %task_mem, ptr %tl_p\n\
  br label %after_link\n\
after_link:\n\
{noheap_link_unlock}\
  br i1 %is_se, label %enqueue_serial, label %chk_pinned\n\
enqueue_serial:\n\
  store ptr %cur_se, ptr %wo_p\n\
  call void @__zil_serial_exec_enqueue(ptr %cur_se, ptr %w_p)\n\
  ret ptr %task_mem\n\
chk_pinned:\n\
  %is_pinned = icmp ne i32 %pinned, 0\n\
  br i1 %is_pinned, label %set_owner, label %enqueue_pool\n\
set_owner:\n\
  %hp_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 10\n\
  store i32 1, ptr %hp_p\n\
  %cur_w = call ptr @__zil_async_cur_waker()\n\
  store ptr %cur_w, ptr %wo_p\n\
  ret ptr %task_mem\n\
enqueue_pool:\n\
  call void @__zil_async_pool_enqueue_global(ptr %w_p)\n\
  ret ptr %task_mem\n\
}}\n\
define {linkage}ptr @__zil_async_task_spawn(ptr %scope, ptr %task_mem, i32 %pinned, ptr %frame, ptr %poll_fn, ptr %drop_fn, ptr %res_ptr, ptr %res_drop_fn) {{\n\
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
  %st_raw = load atomic i32, ptr %st_p acquire, align 4\n\
  %st = and i32 %st_raw, 3\n\
  %is_run = icmp eq i32 %st, 0\n\
  br i1 %is_run, label %check_pin, label %check_q\n\
check_q:\n\
  %q_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 3\n\
  %qv_raw = load atomic i32, ptr %q_p acquire, align 4\n\
  %qv = and i32 %qv_raw, 1\n\
  %is_q = icmp ne i32 %qv, 0\n\
  br i1 %is_q, label %ret_done, label %still_running\n\
ret_done:\n\
  ret i32 %st\n\
check_pin:\n\
  %pin_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 2\n\
  %pin = load i32, ptr %pin_p\n\
  %is_pinned = icmp eq i32 %pin, 1\n\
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
  %st_raw = load atomic i32, ptr %st_p acquire, align 4\n\
  %st = and i32 %st_raw, 3\n\
  %done = icmp ne i32 %st, 0\n\
  br i1 %done, label %ret_true, label %chk_pin\n\
chk_pin:\n\
  %pin_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 2\n\
  %pin = load i32, ptr %pin_p\n\
  %is_pin = icmp eq i32 %pin, 1\n\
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
    let _ = write!(
        out,
        "define internal i1 @__zil_async_scope_step_pinned(ptr %scope, ptr %skip) {{\n\
entry:\n\
  %is_null = icmp eq ptr %scope, null\n\
  br i1 %is_null, label %ret_false, label %chk_has_pin\n\
chk_has_pin:\n\
  %hp_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 10\n\
  %hp = load i32, ptr %hp_p\n\
  %no_pin = icmp eq i32 %hp, 0\n\
  br i1 %no_pin, label %ret_false, label %start\n\
start:\n\
{noheap_walk_enter}\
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
  %is_p = icmp eq i32 %pin, 1\n\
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
{noheap_walk_exit}\
  ret i1 %more_pin\n\
ret_false:\n\
  ret i1 false\n\
}}\n"
    );

    // 6. `@__zil_async_task_step(ptr %task, ptr %node) -> i32`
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
  %st2_raw = load atomic i32, ptr %st_p acquire, align 4\n\
  %st2 = and i32 %st2_raw, 3\n\
  %s2_zero = icmp eq i32 %st2, 0\n\
  br i1 %s2_zero, label %chk_pin_self, label %park_quiesce\n\
chk_pin_self:\n\
  %pin_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 2\n\
  %pin = load i32, ptr %pin_p\n\
  %is_pin = icmp eq i32 %pin, 1\n\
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
  %prev_s = atomicrmw or ptr %st_p, i32 4 seq_cst, align 4\n\
  %ps_bits = and i32 %prev_s, 3\n\
  %ps_done = icmp ne i32 %ps_bits, 0\n\
  br i1 %ps_done, label %retry, label %do_park_st\n\
do_park_st:\n\
  %pk = call i32 @__zil_async_park_i32(ptr %node, ptr %st_p, i32 4, ptr null)\n\
  %pk_chg = icmp eq i32 %pk, 0\n\
  br i1 %pk_chg, label %retry, label %ret_zero\n\
park_quiesce:\n\
  %q_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 3\n\
  %prev_q = atomicrmw or ptr %q_p, i32 2 seq_cst, align 4\n\
  %pq_bit = and i32 %prev_q, 1\n\
  %pq_done = icmp ne i32 %pq_bit, 0\n\
  br i1 %pq_done, label %retry, label %do_park_q\n\
do_park_q:\n\
  %exp_q = or i32 %prev_q, 2\n\
  %pkq = call i32 @__zil_async_park_i32(ptr %node, ptr %q_p, i32 %exp_q, ptr null)\n\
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
  %sw_p = getelementptr inbounds %__zil_async_scope, ptr %sc, i32 0, i32 2\n\
  store atomic i32 1, ptr %sw_p seq_cst, align 4\n\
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
  %st0_raw = load atomic i32, ptr %st_p acquire, align 4\n\
  %st0 = and i32 %st0_raw, 3\n\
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
  call void @__zil_async_pool_enqueue_global(ptr %w_p)\n\
  br label %done\n\
inline_done:\n\
  call void @__zil_async_task_finish(ptr %task, i32 %pst)\n\
  br label %done\n\
fallback_wake:\n\
  call void @__zil_async_waker_wake(ptr %w_p)\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n"
    );

    let drop_handle_post_ir = if no_heap.is_some() {
        let claim_ir = if uses_bounded_async {
            "  %grp_dh = call ptr @__zil_async_task_claim_group(ptr %task)\n"
        } else {
            ""
        };
        let finish_grp_ir = if uses_bounded_async {
            "  call void @__zil_async_group_finish_release(ptr %grp_dh)\n"
        } else {
            ""
        };
        format!(
            "after_det:\n\
  call void @__zil_noheap_lock()\n\
  %q_dh_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 3\n\
  %prev_dh = atomicrmw or ptr %q_dh_p, i32 4 seq_cst, align 4\n\
  %q_dh_bit = and i32 %prev_dh, 1\n\
  %dh_is_q = icmp ne i32 %q_dh_bit, 0\n\
  br i1 %dh_is_q, label %dh_fin, label %dh_unlock\n\
dh_fin:\n\
  %dh_unl = call i1 @__zil_noheap_try_unlink_locked(ptr %sc, ptr %task)\n\
  br i1 %dh_unl, label %dh_free, label %dh_defer\n\
dh_free:\n\
{claim_ir}\
  call void @__zil_noheap_release_slot(ptr %task)\n\
{finish_grp_ir}\
  br label %dh_unlock\n\
dh_defer:\n\
  %__dh_r = atomicrmw or ptr %q_dh_p, i32 8 seq_cst, align 4\n\
  br label %dh_unlock\n\
dh_unlock:\n\
  call void @__zil_noheap_unlock()\n\
  br label %done\n"
        )
    } else {
        let host_dh_rel_grp = if uses_bounded_async {
            "  call void @__zil_async_task_release_group(ptr %task)\n"
        } else {
            ""
        };
        format!(
            "after_det:\n\
  %q_dh_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 3\n\
  %prev_dh = atomicrmw or ptr %q_dh_p, i32 4 seq_cst, align 4\n\
  %q_dh_ec = and i32 %prev_dh, 16\n\
  %dh_is_last = icmp ne i32 %q_dh_ec, 0\n\
  br i1 %dh_is_last, label %dh_rel_both, label %done\n\
dh_rel_both:\n\
{host_dh_rel_grp}\
  br label %dh_wait_q\n\
dh_wait_q:\n\
  %q_spin = load atomic i32, ptr %q_dh_p acquire, align 4\n\
  %q_is_1 = and i32 %q_spin, 1\n\
  %q_ready = icmp ne i32 %q_is_1, 0\n\
  br i1 %q_ready, label %dh_mark_recl, label %dh_wait_q\n\
dh_mark_recl:\n\
  %__dh_r = atomicrmw or ptr %q_dh_p, i32 8 seq_cst, align 4\n\
  br label %done\n"
        )
    };
    let finish_wait_ir = if no_heap.is_some() {
        format!(
            "define {linkage}void @__zil_async_task_finish_wait(ptr %task) {{\n\
entry:\n\
  call void @__zil_async_task_drop_handle(ptr %task)\n\
  ret void\n\
}}\n"
        )
    } else {
        let host_fw_rel_grp = if uses_bounded_async {
            "  call void @__zil_async_task_release_group(ptr %task)\n"
        } else {
            ""
        };
        let fw_q_val = 29;
        format!(
            "define {linkage}void @__zil_async_task_finish_wait(ptr %task) {{\n\
entry:\n\
  %is_null = icmp eq ptr %task, null\n\
  br i1 %is_null, label %done, label %rel\n\
rel:\n\
{host_fw_rel_grp}\
  %q_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 3\n\
  store atomic i32 {fw_q_val}, ptr %q_p release, align 4\n\
  %sc_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 14\n\
  %sc = load ptr, ptr %sc_p\n\
  %has_sc = icmp ne ptr %sc, null\n\
  br i1 %has_sc, label %chk_det, label %done\n\
chk_det:\n\
  %det_p = getelementptr inbounds %__zil_async_scope, ptr %sc, i32 0, i32 9\n\
  %d0 = load atomic i32, ptr %det_p monotonic, align 4\n\
  %need_d = icmp eq i32 %d0, 0\n\
  br i1 %need_d, label %set_det, label %done\n\
set_det:\n\
  store atomic i32 1, ptr %det_p release, align 4\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n"
        )
    };
    let _ = write!(
        out,
        "define {linkage}void @__zil_async_task_drop_handle(ptr %task) {{\n\
entry:\n\
  %is_null = icmp eq ptr %task, null\n\
  br i1 %is_null, label %done, label %set\n\
set:\n\
  %hd_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 4\n\
  %__hd1 = atomicrmw xchg ptr %hd_p, i32 1 seq_cst, align 4\n\
  %st_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 0\n\
  %st_raw = load atomic i32, ptr %st_p seq_cst, align 4\n\
  %st0 = and i32 %st_raw, 3\n\
  %is_fin = icmp ne i32 %st0, 0\n\
  br i1 %is_fin, label %drop_now, label %mark_det\n\
drop_now:\n\
  call void @__zil_async_task_drop_result(ptr %task)\n\
  br label %mark_det\n\
mark_det:\n\
  %sc_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 14\n\
  %sc = load ptr, ptr %sc_p\n\
  %has_sc = icmp ne ptr %sc, null\n\
  br i1 %has_sc, label %set_det, label %after_det\n\
set_det:\n\
  %det_p = getelementptr inbounds %__zil_async_scope, ptr %sc, i32 0, i32 9\n\
  store atomic i32 1, ptr %det_p release, align 4\n\
  br label %after_det\n\
{drop_handle_post_ir}\
done:\n\
  ret void\n\
}}\n\
{finish_wait_ir}\
define {linkage}void @__zil_async_task_drop_result(ptr %task) {{\n\
entry:\n\
  %st_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 0\n\
  %st_raw = load atomic i32, ptr %st_p acquire, align 4\n\
  %st = and i32 %st_raw, 3\n\
  %is_done = icmp ne i32 %st, 0\n\
  br i1 %is_done, label %chk_ready, label %ret_early\n\
chk_ready:\n\
  %is_ready = icmp eq i32 %st, 1\n\
  br i1 %is_ready, label %check_cons, label %done\n\
check_cons:\n\
  %rc_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 5\n\
  %cas = cmpxchg ptr %rc_p, i32 0, i32 1 acq_rel acquire\n\
  %won = extractvalue {{ i32, i1 }} %cas, 1\n\
  br i1 %won, label %do_drop, label %done\n\
do_drop:\n\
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
  ret void\n\
ret_early:\n\
  ret void\n\
}}\n"
    );

    // 9. `@__zil_async_scope_cancel_all` & `@__zil_async_scope_poll_drain(ptr %scope, ptr %node)`
    let noheap_drain_guard = if no_heap.is_some() {
        "  call void @__zil_noheap_scope_mark_draining(ptr %scope)\n"
    } else {
        ""
    };
    let host_free_loop_rel_grp = if uses_bounded_async && no_heap.is_none() {
        "  call void @__zil_async_task_release_group(ptr %fcur)\n"
    } else {
        ""
    };
    let _ = write!(
        out,
        "define {linkage}void @__zil_async_scope_cancel_all(ptr %scope) {{\n\
entry:\n\
  %is_null = icmp eq ptr %scope, null\n\
  br i1 %is_null, label %done, label %pass1_start\n\
pass1_start:\n\
{noheap_drain_guard}\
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
define {linkage}i1 @__zil_async_scope_has_unfinished(ptr %scope) {{\n\
entry:\n\
  %is_null = icmp eq ptr %scope, null\n\
  br i1 %is_null, label %ret_false, label %start\n\
start:\n\
  %hd_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 0\n\
  %hd = load ptr, ptr %hd_p\n\
  br label %loop\n\
loop:\n\
  %cur = phi ptr [ %hd, %start ], [ %next, %next_iter ]\n\
  %end = icmp eq ptr %cur, null\n\
  br i1 %end, label %ret_false, label %check\n\
check:\n\
  %st_p = getelementptr inbounds %__zil_async_task, ptr %cur, i32 0, i32 0\n\
  %st_raw = load atomic i32, ptr %st_p acquire, align 4\n\
  %st = and i32 %st_raw, 3\n\
  %is_run = icmp eq i32 %st, 0\n\
  br i1 %is_run, label %ret_true, label %check_q\n\
check_q:\n\
  %q_p = getelementptr inbounds %__zil_async_task, ptr %cur, i32 0, i32 3\n\
  %qv_raw = load atomic i32, ptr %q_p acquire, align 4\n\
  %qv = and i32 %qv_raw, 1\n\
  %is_q = icmp ne i32 %qv, 0\n\
  br i1 %is_q, label %next_iter, label %ret_true\n\
next_iter:\n\
  %nx_p = getelementptr inbounds %__zil_async_task, ptr %cur, i32 0, i32 13\n\
  %next = load ptr, ptr %nx_p\n\
  br label %loop\n\
ret_true:\n\
  ret i1 true\n\
ret_false:\n\
  ret i1 false\n\
}}\n\
define {linkage}i1 @__zil_async_scope_poll_drain(ptr %scope, ptr %node) {{\n\
entry:\n\
  call void @__zil_async_node_disarm(ptr %node)\n\
  %is_null = icmp eq ptr %scope, null\n\
  br i1 %is_null, label %ret_true, label %start\n\
start:\n\
{noheap_drain_guard}\
  %hd_p = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 0\n\
  br label %retry\n\
retry:\n\
  %hd = load ptr, ptr %hd_p\n\
  %empty = icmp eq ptr %hd, null\n\
  br i1 %empty, label %ret_true, label %step_loop\n\
step_loop:\n\
  %cur = phi ptr [ %hd, %retry ], [ %next, %step_tail ]\n\
  %any = phi i1 [ false, %retry ], [ %any_next, %step_tail ]\n\
  %any_pin_n = phi i1 [ false, %retry ], [ %apn_next, %step_tail ]\n\
  %unq_task = phi ptr [ null, %retry ], [ %unq_next, %step_tail ]\n\
  %run_task = phi ptr [ null, %retry ], [ %run_next, %step_tail ]\n\
  %end = icmp eq ptr %cur, null\n\
  br i1 %end, label %after_step, label %step_body\n\
step_body:\n\
  %st = call i32 @__zil_async_task_step_single(ptr %cur)\n\
  %run = icmp eq i32 %st, 0\n\
  %any_next = or i1 %any, %run\n\
  br i1 %run, label %chk_run_kind, label %step_tail\n\
chk_run_kind:\n\
  %cst_p = getelementptr inbounds %__zil_async_task, ptr %cur, i32 0, i32 0\n\
  %cst_raw = load atomic i32, ptr %cst_p acquire, align 4\n\
  %cst = and i32 %cst_raw, 3\n\
  %is_unq = icmp ne i32 %cst, 0\n\
  %unq_upd = select i1 %is_unq, ptr %cur, ptr %unq_task\n\
  %is_still_run = icmp eq i32 %cst, 0\n\
  %no_rt = icmp eq ptr %run_task, null\n\
  %take_rt = and i1 %is_still_run, %no_rt\n\
  %run_upd = select i1 %take_rt, ptr %cur, ptr %run_task\n\
  %pin_p = getelementptr inbounds %__zil_async_task, ptr %cur, i32 0, i32 2\n\
  %pin = load i32, ptr %pin_p\n\
  %is_pin = icmp eq i32 %pin, 1\n\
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
  %pq = atomicrmw or ptr %uq_p, i32 2 seq_cst, align 4\n\
  %pq_bit = and i32 %pq, 1\n\
  %pq_done = icmp ne i32 %pq_bit, 0\n\
  br i1 %pq_done, label %retry, label %do_park_unq\n\
do_park_unq:\n\
  %exp_uq = or i32 %pq, 2\n\
  %pku = call i32 @__zil_async_park_i32(ptr %node, ptr %uq_p, i32 %exp_uq, ptr null)\n\
  %pku_chg = icmp eq i32 %pku, 0\n\
  br i1 %pku_chg, label %retry, label %ret_false\n\
chk_rt:\n\
  %has_rt = icmp ne ptr %run_task, null\n\
  br i1 %has_rt, label %park_rt, label %retry\n\
park_rt:\n\
  %rt_st_p = getelementptr inbounds %__zil_async_task, ptr %run_task, i32 0, i32 0\n\
  %pr = atomicrmw or ptr %rt_st_p, i32 4 seq_cst, align 4\n\
  %pr_bits = and i32 %pr, 3\n\
  %pr_done = icmp ne i32 %pr_bits, 0\n\
  br i1 %pr_done, label %retry, label %do_park_rt\n\
do_park_rt:\n\
  %pkr = call i32 @__zil_async_park_i32(ptr %node, ptr %rt_st_p, i32 4, ptr null)\n\
  %pkr_chg = icmp eq i32 %pkr, 0\n\
  br i1 %pkr_chg, label %retry, label %ret_false\n\
free_loop:\n\
  %fcur = phi ptr [ %hd, %after_step ], [ %fnext, %free_body ]\n\
  %fend = icmp eq ptr %fcur, null\n\
  br i1 %fend, label %clear_head, label %free_body\n\
free_body:\n\
  %fnx_p = getelementptr inbounds %__zil_async_task, ptr %fcur, i32 0, i32 13\n\
  %fnext = load ptr, ptr %fnx_p\n\
  call void @__zil_async_task_drop_result(ptr %fcur)\n\
{host_free_loop_rel_grp}\
  br label %free_loop\n\
clear_head:\n\
  call void @__zil_async_scope_free_slabs(ptr %scope)\n\
  store ptr null, ptr %hd_p\n\
  %tl_clr = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 7\n\
  %rh_clr = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 8\n\
  %hp_clr = getelementptr inbounds %__zil_async_scope, ptr %scope, i32 0, i32 10\n\
  store ptr null, ptr %tl_clr\n\
  store ptr null, ptr %rh_clr\n\
  store i32 0, ptr %hp_clr\n\
  br label %ret_true\n\
ret_false:\n\
  ret i1 false\n\
ret_true:\n\
  ret i1 true\n\
}}\n"
    );
}
