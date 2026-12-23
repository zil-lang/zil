//! 16-shard independent binary min-heap timer queues decoupled from the
//! executor ready-queue lock (`__zil_async_sleep_arm`, `__zil_async_sleep_poll`,
//! `__zil_async_timer_disarm`, `__zil_async_timer_pop_expired`,
//! `__zil_async_timer_earliest_ns`).
//!
//! `%__zil_timer_shard = type { [8 x i64] mu, ptr data, i64 len, i64 cap, i64 earliest_ns, [4 x i64] pad }`
//! Each shard is 128 bytes (2 cache lines) with its own mutex and atomic
//! `earliest_ns` (`0x7FFFFFFFFFFFFFFF` when empty). `@__zil_timer_active` tracks
//! the total armed count so non-timer workloads skip all timer checks in one
//! relaxed/acquire load.

use std::fmt::Write as _;

pub(super) fn emit_defs(out: &mut String, linkage: &str, no_heap: bool) {
    if no_heap {
        emit_noheap_intrusive_defs(out, linkage);
        return;
    }
    let _ = write!(
        out,
        "\n@__zil_timer_init_state = internal global i32 0\n\
@__zil_timer_active = internal global i32 0\n\
@__zil_timer_shards = internal global [16 x %__zil_timer_shard] zeroinitializer, align 64\n\
define internal void @__zil_timer_ensure() {{\n\
entry:\n\
  %s0 = load atomic i32, ptr @__zil_timer_init_state acquire, align 4\n\
  %ready = icmp eq i32 %s0, 2\n\
  br i1 %ready, label %done, label %try_init\n\
try_init:\n\
  %cas = cmpxchg ptr @__zil_timer_init_state, i32 0, i32 1 acq_rel acquire\n\
  %won = extractvalue {{ i32, i1 }} %cas, 1\n\
  br i1 %won, label %do_init, label %wait_init\n\
do_init:\n\
  br label %loop\n\
loop:\n\
  %i = phi i64 [ 0, %do_init ], [ %inext, %body ]\n\
  %more = icmp slt i64 %i, 16\n\
  br i1 %more, label %body, label %init_done\n\
body:\n\
  %ep = getelementptr inbounds [16 x %__zil_timer_shard], ptr @__zil_timer_shards, i64 0, i64 %i, i32 4\n\
  store atomic i64 9223372036854775807, ptr %ep release, align 8\n\
  %inext = add i64 %i, 1\n\
  br label %loop\n\
init_done:\n\
  store atomic i32 2, ptr @__zil_timer_init_state release, align 4\n\
  ret void\n\
wait_init:\n\
  %sw = load atomic i32, ptr @__zil_timer_init_state acquire, align 4\n\
  %ok = icmp eq i32 %sw, 2\n\
  br i1 %ok, label %done, label %wait_init\n\
done:\n\
  ret void\n\
}}\n\
define internal ptr @__zil_timer_shard_for(ptr %node) {{\n\
entry:\n\
  %ni = ptrtoint ptr %node to i64\n\
  %s1 = lshr i64 %ni, 6\n\
  %s2 = lshr i64 %ni, 12\n\
  %x = xor i64 %s1, %s2\n\
  %idx = and i64 %x, 15\n\
  %sh = getelementptr inbounds [16 x %__zil_timer_shard], ptr @__zil_timer_shards, i64 0, i64 %idx\n\
  ret ptr %sh\n\
}}\n\
define internal void @__zil_timer_sift_up(ptr %sh, i64 %start_idx) {{\n\
entry:\n\
  %dp = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 1\n\
  %data = load ptr, ptr %dp\n\
  br label %loop\n\
loop:\n\
  %idx = phi i64 [ %start_idx, %entry ], [ %parent, %swap ]\n\
  %is_root = icmp eq i64 %idx, 0\n\
  br i1 %is_root, label %done, label %cmp\n\
cmp:\n\
  %im1 = sub i64 %idx, 1\n\
  %parent = lshr i64 %im1, 1\n\
  %np_p = getelementptr inbounds ptr, ptr %data, i64 %idx\n\
  %pp_p = getelementptr inbounds ptr, ptr %data, i64 %parent\n\
  %n = load ptr, ptr %np_p\n\
  %p = load ptr, ptr %pp_p\n\
  %nd_p = getelementptr inbounds %__zil_wait_node, ptr %n, i32 0, i32 9\n\
  %pd_p = getelementptr inbounds %__zil_wait_node, ptr %p, i32 0, i32 9\n\
  %nd = load i64, ptr %nd_p\n\
  %pd = load i64, ptr %pd_p\n\
  %less = icmp ult i64 %nd, %pd\n\
  br i1 %less, label %swap, label %done\n\
swap:\n\
  store ptr %n, ptr %pp_p\n\
  store ptr %p, ptr %np_p\n\
  %n_hi = getelementptr inbounds %__zil_wait_node, ptr %n, i32 0, i32 1\n\
  %p_hi = getelementptr inbounds %__zil_wait_node, ptr %p, i32 0, i32 1\n\
  %par32 = trunc i64 %parent to i32\n\
  %idx32 = trunc i64 %idx to i32\n\
  store atomic i32 %par32, ptr %n_hi release, align 4\n\
  store atomic i32 %idx32, ptr %p_hi release, align 4\n\
  br label %loop\n\
done:\n\
  ret void\n\
}}\n\
define internal void @__zil_timer_sift_down(ptr %sh, i64 %start_idx) {{\n\
entry:\n\
  %dp = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 1\n\
  %lp_sh = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 2\n\
  %data = load ptr, ptr %dp\n\
  %len = load i64, ptr %lp_sh\n\
  br label %loop\n\
loop:\n\
  %idx = phi i64 [ %start_idx, %entry ], [ %best, %swap ]\n\
  %l1 = shl i64 %idx, 1\n\
  %left = add i64 %l1, 1\n\
  %has_left = icmp ult i64 %left, %len\n\
  br i1 %has_left, label %chk_left, label %done\n\
chk_left:\n\
  %ip = getelementptr inbounds ptr, ptr %data, i64 %idx\n\
  %lp = getelementptr inbounds ptr, ptr %data, i64 %left\n\
  %in = load ptr, ptr %ip\n\
  %ln = load ptr, ptr %lp\n\
  %id_p = getelementptr inbounds %__zil_wait_node, ptr %in, i32 0, i32 9\n\
  %ld_p = getelementptr inbounds %__zil_wait_node, ptr %ln, i32 0, i32 9\n\
  %id = load i64, ptr %id_p\n\
  %ld = load i64, ptr %ld_p\n\
  %l_lt = icmp ult i64 %ld, %id\n\
  %best1 = select i1 %l_lt, i64 %left, i64 %idx\n\
  %bd1 = select i1 %l_lt, i64 %ld, i64 %id\n\
  %right = add i64 %left, 1\n\
  %has_right = icmp ult i64 %right, %len\n\
  br i1 %has_right, label %chk_right, label %decide\n\
chk_right:\n\
  %rp = getelementptr inbounds ptr, ptr %data, i64 %right\n\
  %rn = load ptr, ptr %rp\n\
  %rd_p = getelementptr inbounds %__zil_wait_node, ptr %rn, i32 0, i32 9\n\
  %rd = load i64, ptr %rd_p\n\
  %r_lt = icmp ult i64 %rd, %bd1\n\
  %best2 = select i1 %r_lt, i64 %right, i64 %best1\n\
  br label %decide\n\
decide:\n\
  %best = phi i64 [ %best1, %chk_left ], [ %best2, %chk_right ]\n\
  %moved = icmp ne i64 %best, %idx\n\
  br i1 %moved, label %swap, label %done\n\
swap:\n\
  %bp = getelementptr inbounds ptr, ptr %data, i64 %best\n\
  %bn = load ptr, ptr %bp\n\
  store ptr %bn, ptr %ip\n\
  store ptr %in, ptr %bp\n\
  %b_hi = getelementptr inbounds %__zil_wait_node, ptr %bn, i32 0, i32 1\n\
  %i_hi = getelementptr inbounds %__zil_wait_node, ptr %in, i32 0, i32 1\n\
  %idx32 = trunc i64 %idx to i32\n\
  %best32 = trunc i64 %best to i32\n\
  store atomic i32 %idx32, ptr %b_hi release, align 4\n\
  store atomic i32 %best32, ptr %i_hi release, align 4\n\
  br label %loop\n\
done:\n\
  ret void\n\
}}\n\
define internal void @__zil_timer_update_earliest_locked(ptr %sh) {{\n\
entry:\n\
  %lp = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 2\n\
  %ep = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 4\n\
  %len = load i64, ptr %lp\n\
  %empty = icmp eq i64 %len, 0\n\
  br i1 %empty, label %set_max, label %set_root\n\
set_max:\n\
  store atomic i64 9223372036854775807, ptr %ep release, align 8\n\
  ret void\n\
set_root:\n\
  %dp = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 1\n\
  %data = load ptr, ptr %dp\n\
  %root = load ptr, ptr %data\n\
  %dl_p = getelementptr inbounds %__zil_wait_node, ptr %root, i32 0, i32 9\n\
  %dl = load i64, ptr %dl_p\n\
  store atomic i64 %dl, ptr %ep release, align 8\n\
  ret void\n\
}}\n\
define internal void @__zil_timer_remove_at_locked(ptr %sh, i64 %idx) {{\n\
entry:\n\
  %dp = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 1\n\
  %lp_sh = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 2\n\
  %data = load ptr, ptr %dp\n\
  %len = load i64, ptr %lp_sh\n\
  %nlen = sub i64 %len, 1\n\
  store i64 %nlen, ptr %lp_sh\n\
  %__adec = atomicrmw sub ptr @__zil_timer_active, i32 1 release, align 4\n\
  %rp = getelementptr inbounds ptr, ptr %data, i64 %idx\n\
  %rem = load ptr, ptr %rp\n\
  %r_hi = getelementptr inbounds %__zil_wait_node, ptr %rem, i32 0, i32 1\n\
  store atomic i32 -1, ptr %r_hi release, align 4\n\
  %was_last = icmp eq i64 %idx, %nlen\n\
  br i1 %was_last, label %upd_earliest, label %move_last\n\
move_last:\n\
  %lp = getelementptr inbounds ptr, ptr %data, i64 %nlen\n\
  %last = load ptr, ptr %lp\n\
  store ptr %last, ptr %rp\n\
  %l_hi = getelementptr inbounds %__zil_wait_node, ptr %last, i32 0, i32 1\n\
  %idx32 = trunc i64 %idx to i32\n\
  store atomic i32 %idx32, ptr %l_hi release, align 4\n\
  call void @__zil_timer_sift_up(ptr %sh, i64 %idx)\n\
  %cur_hi = load atomic i32, ptr %l_hi acquire, align 4\n\
  %cur64 = sext i32 %cur_hi to i64\n\
  call void @__zil_timer_sift_down(ptr %sh, i64 %cur64)\n\
  br label %upd_earliest\n\
upd_earliest:\n\
  call void @__zil_timer_update_earliest_locked(ptr %sh)\n\
  ret void\n\
}}\n\
define internal void @__zil_async_timer_disarm(ptr %node) {{\n\
entry:\n\
  %hi_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 1\n\
  %hi0 = load atomic i32, ptr %hi_p acquire, align 4\n\
  %in_fast = icmp sge i32 %hi0, 0\n\
  br i1 %in_fast, label %lock_rem, label %clear_ta\n\
lock_rem:\n\
  %sh = call ptr @__zil_timer_shard_for(ptr %node)\n\
  %mu = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 0\n\
  call void @__zil_park_lock(ptr %mu)\n\
  %hi = load atomic i32, ptr %hi_p acquire, align 4\n\
  %in_heap = icmp sge i32 %hi, 0\n\
  br i1 %in_heap, label %do_rem, label %unlock\n\
do_rem:\n\
  %hi64 = sext i32 %hi to i64\n\
  call void @__zil_timer_remove_at_locked(ptr %sh, i64 %hi64)\n\
  br label %unlock\n\
unlock:\n\
  call void @__zil_park_unlock(ptr %mu)\n\
  br label %clear_ta\n\
clear_ta:\n\
  %ta_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 2\n\
  store i32 0, ptr %ta_p\n\
  ret void\n\
}}\n\
define internal i64 @__zil_async_timer_earliest_ns() {{\n\
entry:\n\
  %act = load atomic i32, ptr @__zil_timer_active acquire, align 4\n\
  %none = icmp sle i32 %act, 0\n\
  br i1 %none, label %ret_max, label %chk_init\n\
chk_init:\n\
  %st = load atomic i32, ptr @__zil_timer_init_state acquire, align 4\n\
  %ready = icmp eq i32 %st, 2\n\
  br i1 %ready, label %scan, label %ret_max\n\
scan:\n\
  br label %loop\n\
loop:\n\
  %i = phi i64 [ 0, %scan ], [ %inext, %step ]\n\
  %best = phi i64 [ 9223372036854775807, %scan ], [ %nbest, %step ]\n\
  %more = icmp slt i64 %i, 16\n\
  br i1 %more, label %step, label %done\n\
step:\n\
  %ep = getelementptr inbounds [16 x %__zil_timer_shard], ptr @__zil_timer_shards, i64 0, i64 %i, i32 4\n\
  %e = load atomic i64, ptr %ep acquire, align 8\n\
  %lt = icmp ult i64 %e, %best\n\
  %nbest = select i1 %lt, i64 %e, i64 %best\n\
  %inext = add i64 %i, 1\n\
  br label %loop\n\
done:\n\
  ret i64 %best\n\
ret_max:\n\
  ret i64 9223372036854775807\n\
}}\n\
define internal i32 @__zil_async_timer_pop_expired(ptr %out_buf, i32 %max_n) {{\n\
entry:\n\
  %act = load atomic i32, ptr @__zil_timer_active acquire, align 4\n\
  %none = icmp sle i32 %act, 0\n\
  br i1 %none, label %ret_zero, label %chk_init\n\
chk_init:\n\
  %st = load atomic i32, ptr @__zil_timer_init_state acquire, align 4\n\
  %ready = icmp eq i32 %st, 2\n\
  br i1 %ready, label %start, label %ret_zero\n\
ret_zero:\n\
  ret i32 0\n\
start:\n\
  %now = call i64 @__zil_os_now_ns()\n\
  br label %shard_loop\n\
shard_loop:\n\
  %si = phi i64 [ 0, %start ], [ %si_next, %shard_next ]\n\
  %cnt = phi i32 [ 0, %start ], [ %cnt_out, %shard_next ]\n\
  %s_more = icmp slt i64 %si, 16\n\
  %c_room = icmp slt i32 %cnt, %max_n\n\
  %go = and i1 %s_more, %c_room\n\
  br i1 %go, label %chk_shard, label %done\n\
chk_shard:\n\
  %sh = getelementptr inbounds [16 x %__zil_timer_shard], ptr @__zil_timer_shards, i64 0, i64 %si\n\
  %ep = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 4\n\
  %e0 = load atomic i64, ptr %ep acquire, align 8\n\
  %due = icmp ule i64 %e0, %now\n\
  br i1 %due, label %lock_shard, label %shard_next\n\
lock_shard:\n\
  %mu = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 0\n\
  call void @__zil_park_lock(ptr %mu)\n\
  %lp_sh = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 2\n\
  %dp_sh = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 1\n\
  br label %pop_loop\n\
pop_loop:\n\
  %pcnt = phi i32 [ %cnt, %lock_shard ], [ %pcnt1, %do_pop ]\n\
  %full = icmp sge i32 %pcnt, %max_n\n\
  br i1 %full, label %unlock_shard, label %chk_len\n\
chk_len:\n\
  %len = load i64, ptr %lp_sh\n\
  %has = icmp sgt i64 %len, 0\n\
  br i1 %has, label %chk_root, label %unlock_shard\n\
chk_root:\n\
  %data = load ptr, ptr %dp_sh\n\
  %root = load ptr, ptr %data\n\
  %dl_p = getelementptr inbounds %__zil_wait_node, ptr %root, i32 0, i32 9\n\
  %dl = load i64, ptr %dl_p\n\
  %exp = icmp ule i64 %dl, %now\n\
  br i1 %exp, label %do_pop, label %unlock_shard\n\
do_pop:\n\
  %wp = getelementptr inbounds %__zil_wait_node, ptr %root, i32 0, i32 4\n\
  %w = load ptr, ptr %wp\n\
  call void @__zil_async_waker_pin(ptr %w)\n\
  call void @__zil_timer_remove_at_locked(ptr %sh, i64 0)\n\
  %c64 = sext i32 %pcnt to i64\n\
  %slot = getelementptr inbounds ptr, ptr %out_buf, i64 %c64\n\
  store ptr %w, ptr %slot\n\
  %pcnt1 = add i32 %pcnt, 1\n\
  br label %pop_loop\n\
unlock_shard:\n\
  call void @__zil_park_unlock(ptr %mu)\n\
  br label %shard_next\n\
shard_next:\n\
  %cnt_out = phi i32 [ %cnt, %chk_shard ], [ %pcnt, %unlock_shard ]\n\
  %si_next = add i64 %si, 1\n\
  br label %shard_loop\n\
done:\n\
  ret i32 %cnt\n\
}}\n\
define {linkage}i32 @__zil_async_sleep_arm(ptr %node, i64 %deadline_ns, ptr %cancel_ptr) {{\n\
entry:\n\
  call void @__zil_async_node_disarm(ptr %node)\n\
  %has_c = icmp ne ptr %cancel_ptr, null\n\
  br i1 %has_c, label %chk_c1, label %chk_now\n\
chk_c1:\n\
  %c1 = load atomic i32, ptr %cancel_ptr acquire, align 4\n\
  %is_c1 = icmp ne i32 %c1, 0\n\
  br i1 %is_c1, label %ret_canc, label %chk_now\n\
chk_now:\n\
  %now = call i64 @__zil_os_now_ns()\n\
  %done_now = icmp uge i64 %now, %deadline_ns\n\
  br i1 %done_now, label %ret_ready, label %arm\n\
arm:\n\
  call void @__zil_async_exec_ensure()\n\
  call void @__zil_timer_ensure()\n\
  %sh = call ptr @__zil_timer_shard_for(ptr %node)\n\
  %mu = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 0\n\
  %dp = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 1\n\
  %lp = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 2\n\
  %cp = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 3\n\
  %ep = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 4\n\
  call void @__zil_park_lock(ptr %mu)\n\
  %old_earliest = load atomic i64, ptr %ep acquire, align 8\n\
  %len = load i64, ptr %lp\n\
  %cap = load i64, ptr %cp\n\
  %need_grow = icmp eq i64 %len, %cap\n\
  br i1 %need_grow, label %grow, label %insert\n\
grow:\n\
  %is0 = icmp eq i64 %cap, 0\n\
  %c2 = shl i64 %cap, 1\n\
  %ncap = select i1 %is0, i64 32, i64 %c2\n\
  %bytes = shl i64 %ncap, 3\n\
  %old_d = load ptr, ptr %dp\n\
  %new_d = call ptr @realloc(ptr %old_d, i64 %bytes)\n\
  %oom = icmp eq ptr %new_d, null\n\
  br i1 %oom, label %fail_oom, label %save_cap\n\
fail_oom:\n\
  call void @abort()\n\
  unreachable\n\
save_cap:\n\
  store ptr %new_d, ptr %dp\n\
  store i64 %ncap, ptr %cp\n\
  br label %insert\n\
insert:\n\
  %data = load ptr, ptr %dp\n\
  %w = call ptr @__zil_async_cur_waker()\n\
  %hi_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 1\n\
  %ta_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 2\n\
  %wp = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 4\n\
  %dl_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 9\n\
  %len32 = trunc i64 %len to i32\n\
  store atomic i32 %len32, ptr %hi_p release, align 4\n\
  store i32 1, ptr %ta_p\n\
  store ptr %w, ptr %wp\n\
  store i64 %deadline_ns, ptr %dl_p\n\
  %slot = getelementptr inbounds ptr, ptr %data, i64 %len\n\
  store ptr %node, ptr %slot\n\
  %nlen = add i64 %len, 1\n\
  store i64 %nlen, ptr %lp\n\
  %__ainc = atomicrmw add ptr @__zil_timer_active, i32 1 seq_cst, align 4\n\
  call void @__zil_timer_sift_up(ptr %sh, i64 %len)\n\
  %is_earlier = icmp ult i64 %deadline_ns, %old_earliest\n\
  br i1 %is_earlier, label %upd_e, label %unlock\n\
upd_e:\n\
  store atomic i64 %deadline_ns, ptr %ep seq_cst, align 8\n\
  br label %unlock\n\
unlock:\n\
  call void @__zil_park_unlock(ptr %mu)\n\
  br i1 %is_earlier, label %chk_wake_exec, label %after_wake\n\
chk_wake_exec:\n\
  %slp = load atomic i32, ptr @__zil_exec_sleeping seq_cst, align 4\n\
  %has_slp = icmp sgt i32 %slp, 0\n\
  br i1 %has_slp, label %wake_exec, label %after_wake\n\
wake_exec:\n\
  call void @__zil_async_pool_wake_sleepers(i1 true)\n\
  br label %after_wake\n\
after_wake:\n\
  br i1 %has_c, label %chk_c2, label %ret_pend\n\
chk_c2:\n\
  %c2v = load atomic i32, ptr %cancel_ptr acquire, align 4\n\
  %is_c2 = icmp ne i32 %c2v, 0\n\
  br i1 %is_c2, label %canc_after, label %ret_pend\n\
canc_after:\n\
  call void @__zil_async_timer_disarm(ptr %node)\n\
  ret i32 2\n\
ret_ready:\n\
  ret i32 0\n\
ret_pend:\n\
  ret i32 1\n\
ret_canc:\n\
  ret i32 2\n\
}}\n\
define {linkage}i32 @__zil_async_sleep_poll(ptr %node, i64 %deadline_ns, ptr %cancel_ptr) {{\n\
entry:\n\
  call void @__zil_async_node_disarm(ptr %node)\n\
  %has_c = icmp ne ptr %cancel_ptr, null\n\
  br i1 %has_c, label %chk_c, label %chk_now\n\
chk_c:\n\
  %cv = load atomic i32, ptr %cancel_ptr acquire, align 4\n\
  %is_c = icmp ne i32 %cv, 0\n\
  br i1 %is_c, label %ret_canc, label %chk_now\n\
chk_now:\n\
  %now = call i64 @__zil_os_now_ns()\n\
  %done_now = icmp uge i64 %now, %deadline_ns\n\
  br i1 %done_now, label %ret_ready, label %rearm\n\
rearm:\n\
  %r = call i32 @__zil_async_sleep_arm(ptr %node, i64 %deadline_ns, ptr %cancel_ptr)\n\
  ret i32 %r\n\
ret_ready:\n\
  ret i32 0\n\
ret_canc:\n\
  ret i32 2\n\
}}\n"
    );
}

/// Zero-heap intrusive sorted doubly-linked timer shards: reuses `%__zil_wait_node`
/// fields `7: ptr next` and `8: ptr prev` (guaranteed disjoint from `park.rs` because
/// `@__zil_async_node_disarm` always runs before arming either queue). Supports arbitrary
/// concurrent timers per shard with zero heap allocation and zero fixed shard overflow.
fn emit_noheap_intrusive_defs(out: &mut String, linkage: &str) {
    let _ = write!(
        out,
        "\n@__zil_timer_init_state = internal global i32 0\n\
@__zil_timer_active = internal global i32 0\n\
@__zil_timer_shards = internal global [16 x %__zil_timer_shard] zeroinitializer, align 64\n\
define internal void @__zil_timer_ensure() {{\n\
entry:\n\
  %s0 = load atomic i32, ptr @__zil_timer_init_state acquire, align 4\n\
  %ready = icmp eq i32 %s0, 2\n\
  br i1 %ready, label %done, label %try_init\n\
try_init:\n\
  %cas = cmpxchg ptr @__zil_timer_init_state, i32 0, i32 1 acq_rel acquire\n\
  %won = extractvalue {{ i32, i1 }} %cas, 1\n\
  br i1 %won, label %do_init, label %wait_init\n\
do_init:\n\
  br label %loop\n\
loop:\n\
  %i = phi i64 [ 0, %do_init ], [ %inext, %body ]\n\
  %more = icmp slt i64 %i, 16\n\
  br i1 %more, label %body, label %init_done\n\
body:\n\
  %ep = getelementptr inbounds [16 x %__zil_timer_shard], ptr @__zil_timer_shards, i64 0, i64 %i, i32 4\n\
  store atomic i64 9223372036854775807, ptr %ep release, align 8\n\
  %inext = add i64 %i, 1\n\
  br label %loop\n\
init_done:\n\
  store atomic i32 2, ptr @__zil_timer_init_state release, align 4\n\
  ret void\n\
wait_init:\n\
  %sw = load atomic i32, ptr @__zil_timer_init_state acquire, align 4\n\
  %ok = icmp eq i32 %sw, 2\n\
  br i1 %ok, label %done, label %wait_init\n\
done:\n\
  ret void\n\
}}\n\
define internal ptr @__zil_timer_shard_for(ptr %node) {{\n\
entry:\n\
  %ni = ptrtoint ptr %node to i64\n\
  %s1 = lshr i64 %ni, 6\n\
  %s2 = lshr i64 %ni, 12\n\
  %x = xor i64 %s1, %s2\n\
  %idx = and i64 %x, 15\n\
  %sh = getelementptr inbounds [16 x %__zil_timer_shard], ptr @__zil_timer_shards, i64 0, i64 %idx\n\
  ret ptr %sh\n\
}}\n\
define internal void @__zil_timer_update_earliest_locked(ptr %sh) {{\n\
entry:\n\
  %hp = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 1\n\
  %ep = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 4\n\
  %head = load ptr, ptr %hp\n\
  %empty = icmp eq ptr %head, null\n\
  br i1 %empty, label %set_max, label %set_head\n\
set_max:\n\
  store atomic i64 9223372036854775807, ptr %ep release, align 8\n\
  ret void\n\
set_head:\n\
  %dl_p = getelementptr inbounds %__zil_wait_node, ptr %head, i32 0, i32 9\n\
  %dl = load i64, ptr %dl_p\n\
  store atomic i64 %dl, ptr %ep release, align 8\n\
  ret void\n\
}}\n\
define internal void @__zil_timer_unlink_node_locked(ptr %sh, ptr %node) {{\n\
entry:\n\
  %hp = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 1\n\
  %lp = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 2\n\
  %nx_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 7\n\
  %pv_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 8\n\
  %nx = load ptr, ptr %nx_p\n\
  %pv = load ptr, ptr %pv_p\n\
  store ptr null, ptr %nx_p\n\
  store ptr null, ptr %pv_p\n\
  %has_pv = icmp ne ptr %pv, null\n\
  br i1 %has_pv, label %fix_pv, label %fix_head\n\
fix_pv:\n\
  %pv_nx = getelementptr inbounds %__zil_wait_node, ptr %pv, i32 0, i32 7\n\
  store ptr %nx, ptr %pv_nx\n\
  br label %after_pv\n\
fix_head:\n\
  store ptr %nx, ptr %hp\n\
  br label %after_pv\n\
after_pv:\n\
  %has_nx = icmp ne ptr %nx, null\n\
  br i1 %has_nx, label %fix_nx, label %after_nx\n\
fix_nx:\n\
  %nx_pv = getelementptr inbounds %__zil_wait_node, ptr %nx, i32 0, i32 8\n\
  store ptr %pv, ptr %nx_pv\n\
  br label %after_nx\n\
after_nx:\n\
  %hi_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 1\n\
  store atomic i32 -1, ptr %hi_p release, align 4\n\
  %len = load i64, ptr %lp\n\
  %nlen = sub i64 %len, 1\n\
  store i64 %nlen, ptr %lp\n\
  %__adec = atomicrmw sub ptr @__zil_timer_active, i32 1 release, align 4\n\
  call void @__zil_timer_update_earliest_locked(ptr %sh)\n\
  ret void\n\
}}\n\
define internal void @__zil_async_timer_disarm(ptr %node) {{\n\
entry:\n\
  %hi_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 1\n\
  %hi0 = load atomic i32, ptr %hi_p acquire, align 4\n\
  %in_fast = icmp sge i32 %hi0, 0\n\
  br i1 %in_fast, label %lock_rem, label %clear_ta\n\
lock_rem:\n\
  %sh = call ptr @__zil_timer_shard_for(ptr %node)\n\
  %mu = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 0\n\
  call void @__zil_park_lock(ptr %mu)\n\
  %hi = load atomic i32, ptr %hi_p acquire, align 4\n\
  %in_list = icmp sge i32 %hi, 0\n\
  br i1 %in_list, label %do_rem, label %unlock\n\
do_rem:\n\
  call void @__zil_timer_unlink_node_locked(ptr %sh, ptr %node)\n\
  br label %unlock\n\
unlock:\n\
  call void @__zil_park_unlock(ptr %mu)\n\
  br label %clear_ta\n\
clear_ta:\n\
  %ta_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 2\n\
  store i32 0, ptr %ta_p\n\
  ret void\n\
}}\n\
define internal i64 @__zil_async_timer_earliest_ns() {{\n\
entry:\n\
  %act = load atomic i32, ptr @__zil_timer_active acquire, align 4\n\
  %none = icmp sle i32 %act, 0\n\
  br i1 %none, label %ret_max, label %chk_init\n\
chk_init:\n\
  %st = load atomic i32, ptr @__zil_timer_init_state acquire, align 4\n\
  %ready = icmp eq i32 %st, 2\n\
  br i1 %ready, label %scan, label %ret_max\n\
scan:\n\
  br label %loop\n\
loop:\n\
  %i = phi i64 [ 0, %scan ], [ %inext, %step ]\n\
  %best = phi i64 [ 9223372036854775807, %scan ], [ %nbest, %step ]\n\
  %more = icmp slt i64 %i, 16\n\
  br i1 %more, label %step, label %done\n\
step:\n\
  %ep = getelementptr inbounds [16 x %__zil_timer_shard], ptr @__zil_timer_shards, i64 0, i64 %i, i32 4\n\
  %e = load atomic i64, ptr %ep acquire, align 8\n\
  %lt = icmp ult i64 %e, %best\n\
  %nbest = select i1 %lt, i64 %e, i64 %best\n\
  %inext = add i64 %i, 1\n\
  br label %loop\n\
done:\n\
  ret i64 %best\n\
ret_max:\n\
  ret i64 9223372036854775807\n\
}}\n\
define internal i32 @__zil_async_timer_pop_expired(ptr %out_buf, i32 %max_n) {{\n\
entry:\n\
  %act = load atomic i32, ptr @__zil_timer_active acquire, align 4\n\
  %none = icmp sle i32 %act, 0\n\
  br i1 %none, label %ret_zero, label %chk_init\n\
chk_init:\n\
  %st = load atomic i32, ptr @__zil_timer_init_state acquire, align 4\n\
  %ready = icmp eq i32 %st, 2\n\
  br i1 %ready, label %start, label %ret_zero\n\
ret_zero:\n\
  ret i32 0\n\
start:\n\
  %now = call i64 @__zil_os_now_ns()\n\
  br label %shard_loop\n\
shard_loop:\n\
  %si = phi i64 [ 0, %start ], [ %si_next, %shard_next ]\n\
  %cnt = phi i32 [ 0, %start ], [ %cnt_out, %shard_next ]\n\
  %s_more = icmp slt i64 %si, 16\n\
  %c_room = icmp slt i32 %cnt, %max_n\n\
  %go = and i1 %s_more, %c_room\n\
  br i1 %go, label %chk_shard, label %done\n\
chk_shard:\n\
  %sh = getelementptr inbounds [16 x %__zil_timer_shard], ptr @__zil_timer_shards, i64 0, i64 %si\n\
  %ep = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 4\n\
  %e0 = load atomic i64, ptr %ep acquire, align 8\n\
  %due = icmp ule i64 %e0, %now\n\
  br i1 %due, label %lock_shard, label %shard_next\n\
lock_shard:\n\
  %mu = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 0\n\
  call void @__zil_park_lock(ptr %mu)\n\
  %hp_sh = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 1\n\
  br label %pop_loop\n\
pop_loop:\n\
  %pcnt = phi i32 [ %cnt, %lock_shard ], [ %pcnt1, %do_pop ]\n\
  %full = icmp sge i32 %pcnt, %max_n\n\
  br i1 %full, label %unlock_shard, label %chk_head\n\
chk_head:\n\
  %head = load ptr, ptr %hp_sh\n\
  %has = icmp ne ptr %head, null\n\
  br i1 %has, label %chk_due, label %unlock_shard\n\
chk_due:\n\
  %dl_p = getelementptr inbounds %__zil_wait_node, ptr %head, i32 0, i32 9\n\
  %dl = load i64, ptr %dl_p\n\
  %exp = icmp ule i64 %dl, %now\n\
  br i1 %exp, label %do_pop, label %unlock_shard\n\
do_pop:\n\
  %wp = getelementptr inbounds %__zil_wait_node, ptr %head, i32 0, i32 4\n\
  %w = load ptr, ptr %wp\n\
  call void @__zil_async_waker_pin(ptr %w)\n\
  call void @__zil_timer_unlink_node_locked(ptr %sh, ptr %head)\n\
  %c64 = sext i32 %pcnt to i64\n\
  %slot = getelementptr inbounds ptr, ptr %out_buf, i64 %c64\n\
  store ptr %w, ptr %slot\n\
  %pcnt1 = add i32 %pcnt, 1\n\
  br label %pop_loop\n\
unlock_shard:\n\
  call void @__zil_park_unlock(ptr %mu)\n\
  br label %shard_next\n\
shard_next:\n\
  %cnt_out = phi i32 [ %cnt, %chk_shard ], [ %pcnt, %unlock_shard ]\n\
  %si_next = add i64 %si, 1\n\
  br label %shard_loop\n\
done:\n\
  ret i32 %cnt\n\
}}\n\
define {linkage}i32 @__zil_async_sleep_arm(ptr %node, i64 %deadline_ns, ptr %cancel_ptr) {{\n\
entry:\n\
  call void @__zil_async_node_disarm(ptr %node)\n\
  %has_c = icmp ne ptr %cancel_ptr, null\n\
  br i1 %has_c, label %chk_c1, label %chk_now\n\
chk_c1:\n\
  %c1 = load atomic i32, ptr %cancel_ptr acquire, align 4\n\
  %is_c1 = icmp ne i32 %c1, 0\n\
  br i1 %is_c1, label %ret_canc, label %chk_now\n\
chk_now:\n\
  %now = call i64 @__zil_os_now_ns()\n\
  %done_now = icmp uge i64 %now, %deadline_ns\n\
  br i1 %done_now, label %ret_ready, label %arm\n\
arm:\n\
  call void @__zil_async_exec_ensure()\n\
  call void @__zil_timer_ensure()\n\
  %sh = call ptr @__zil_timer_shard_for(ptr %node)\n\
  %mu = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 0\n\
  %hp = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 1\n\
  %lp = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 2\n\
  %ep = getelementptr inbounds %__zil_timer_shard, ptr %sh, i32 0, i32 4\n\
  call void @__zil_park_lock(ptr %mu)\n\
  %old_earliest = load atomic i64, ptr %ep acquire, align 8\n\
  %w = call ptr @__zil_async_cur_waker()\n\
  %hi_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 1\n\
  %ta_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 2\n\
  %wp = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 4\n\
  %nx_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 7\n\
  %pv_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 8\n\
  %dl_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 9\n\
  store i32 1, ptr %ta_p\n\
  store ptr %w, ptr %wp\n\
  store i64 %deadline_ns, ptr %dl_p\n\
  %head0 = load ptr, ptr %hp\n\
  br label %find_pos\n\
find_pos:\n\
  %cur = phi ptr [ %head0, %arm ], [ %cur_nx, %find_step ]\n\
  %prev = phi ptr [ null, %arm ], [ %cur, %find_step ]\n\
  %has_cur = icmp ne ptr %cur, null\n\
  br i1 %has_cur, label %cmp_dl, label %do_link\n\
cmp_dl:\n\
  %cdl_p = getelementptr inbounds %__zil_wait_node, ptr %cur, i32 0, i32 9\n\
  %cdl = load i64, ptr %cdl_p\n\
  %keep_going = icmp ule i64 %cdl, %deadline_ns\n\
  br i1 %keep_going, label %find_step, label %do_link\n\
find_step:\n\
  %cnx_p = getelementptr inbounds %__zil_wait_node, ptr %cur, i32 0, i32 7\n\
  %cur_nx = load ptr, ptr %cnx_p\n\
  br label %find_pos\n\
do_link:\n\
  store ptr %prev, ptr %pv_p\n\
  store ptr %cur, ptr %nx_p\n\
  %has_prev = icmp ne ptr %prev, null\n\
  br i1 %has_prev, label %link_prev, label %link_head\n\
link_prev:\n\
  %pnx_p = getelementptr inbounds %__zil_wait_node, ptr %prev, i32 0, i32 7\n\
  store ptr %node, ptr %pnx_p\n\
  br label %after_prev\n\
link_head:\n\
  store ptr %node, ptr %hp\n\
  br label %after_prev\n\
after_prev:\n\
  %has_next = icmp ne ptr %cur, null\n\
  br i1 %has_next, label %link_next, label %after_link\n\
link_next:\n\
  %cpv_p = getelementptr inbounds %__zil_wait_node, ptr %cur, i32 0, i32 8\n\
  store ptr %node, ptr %cpv_p\n\
  br label %after_link\n\
after_link:\n\
  store atomic i32 1, ptr %hi_p release, align 4\n\
  %len = load i64, ptr %lp\n\
  %nlen = add i64 %len, 1\n\
  store i64 %nlen, ptr %lp\n\
  %__ainc = atomicrmw add ptr @__zil_timer_active, i32 1 seq_cst, align 4\n\
  %is_earlier = icmp ult i64 %deadline_ns, %old_earliest\n\
  br i1 %is_earlier, label %upd_e, label %unlock\n\
upd_e:\n\
  store atomic i64 %deadline_ns, ptr %ep seq_cst, align 8\n\
  br label %unlock\n\
unlock:\n\
  call void @__zil_park_unlock(ptr %mu)\n\
  br i1 %is_earlier, label %chk_wake_exec, label %after_wake\n\
chk_wake_exec:\n\
  %slp = load atomic i32, ptr @__zil_exec_sleeping seq_cst, align 4\n\
  %has_slp = icmp sgt i32 %slp, 0\n\
  br i1 %has_slp, label %wake_exec, label %after_wake\n\
wake_exec:\n\
  call void @__zil_async_pool_wake_sleepers(i1 true)\n\
  br label %after_wake\n\
after_wake:\n\
  br i1 %has_c, label %chk_c2, label %ret_pend\n\
chk_c2:\n\
  %c2v = load atomic i32, ptr %cancel_ptr acquire, align 4\n\
  %is_c2 = icmp ne i32 %c2v, 0\n\
  br i1 %is_c2, label %canc_after, label %ret_pend\n\
canc_after:\n\
  call void @__zil_async_timer_disarm(ptr %node)\n\
  ret i32 2\n\
ret_ready:\n\
  ret i32 0\n\
ret_pend:\n\
  ret i32 1\n\
ret_canc:\n\
  ret i32 2\n\
}}\n\
define {linkage}i32 @__zil_async_sleep_poll(ptr %node, i64 %deadline_ns, ptr %cancel_ptr) {{\n\
entry:\n\
  call void @__zil_async_node_disarm(ptr %node)\n\
  %has_c = icmp ne ptr %cancel_ptr, null\n\
  br i1 %has_c, label %chk_c, label %chk_now\n\
chk_c:\n\
  %cv = load atomic i32, ptr %cancel_ptr acquire, align 4\n\
  %is_c = icmp ne i32 %cv, 0\n\
  br i1 %is_c, label %ret_canc, label %chk_now\n\
chk_now:\n\
  %now = call i64 @__zil_os_now_ns()\n\
  %done_now = icmp uge i64 %now, %deadline_ns\n\
  br i1 %done_now, label %ret_ready, label %rearm\n\
rearm:\n\
  %r = call i32 @__zil_async_sleep_arm(ptr %node, i64 %deadline_ns, ptr %cancel_ptr)\n\
  ret i32 %r\n\
ret_ready:\n\
  ret i32 0\n\
ret_canc:\n\
  ret i32 2\n\
}}\n"
    );
}
