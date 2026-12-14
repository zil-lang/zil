//! Binary min-heap timer queue integrated with the M:N worker pool condvar
//! (`__zil_async_sleep_arm`, `__zil_async_sleep_poll`,
//! `__zil_async_timer_disarm`, `__zil_async_timer_pop_expired_locked`).
//!
//! All heap mutations occur under `@__zil_exec_mu` so worker threads sleep via
//! `cv_timedwait` directly until the earliest active deadline (zero polling).

use std::fmt::Write as _;

pub(super) fn emit_defs(out: &mut String, linkage: &str) {
    let _ = write!(
        out,
        "\n@__zil_timer_data = internal global ptr null\n\
@__zil_timer_len = internal global i64 0\n\
@__zil_timer_cap = internal global i64 0\n\
define internal void @__zil_timer_sift_up(i64 %start_idx) {{\n\
entry:\n\
  %data = load ptr, ptr @__zil_timer_data\n\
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
  store i32 %par32, ptr %n_hi\n\
  store i32 %idx32, ptr %p_hi\n\
  br label %loop\n\
done:\n\
  ret void\n\
}}\n\
define internal void @__zil_timer_sift_down(i64 %start_idx) {{\n\
entry:\n\
  %data = load ptr, ptr @__zil_timer_data\n\
  %len = load i64, ptr @__zil_timer_len\n\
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
  store i32 %idx32, ptr %b_hi\n\
  store i32 %best32, ptr %i_hi\n\
  br label %loop\n\
done:\n\
  ret void\n\
}}\n\
define internal void @__zil_timer_remove_at_locked(i64 %idx) {{\n\
entry:\n\
  %data = load ptr, ptr @__zil_timer_data\n\
  %len = load i64, ptr @__zil_timer_len\n\
  %nlen = sub i64 %len, 1\n\
  store i64 %nlen, ptr @__zil_timer_len\n\
  %rp = getelementptr inbounds ptr, ptr %data, i64 %idx\n\
  %rem = load ptr, ptr %rp\n\
  %r_hi = getelementptr inbounds %__zil_wait_node, ptr %rem, i32 0, i32 1\n\
  store atomic i32 -1, ptr %r_hi release, align 4\n\
  %was_last = icmp eq i64 %idx, %nlen\n\
  br i1 %was_last, label %done, label %move_last\n\
move_last:\n\
  %lp = getelementptr inbounds ptr, ptr %data, i64 %nlen\n\
  %last = load ptr, ptr %lp\n\
  store ptr %last, ptr %rp\n\
  %l_hi = getelementptr inbounds %__zil_wait_node, ptr %last, i32 0, i32 1\n\
  %idx32 = trunc i64 %idx to i32\n\
  store i32 %idx32, ptr %l_hi\n\
  call void @__zil_timer_sift_up(i64 %idx)\n\
  %cur_hi = load i32, ptr %l_hi\n\
  %cur64 = sext i32 %cur_hi to i64\n\
  call void @__zil_timer_sift_down(i64 %cur64)\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n\
define internal void @__zil_async_timer_disarm(ptr %node) {{\n\
entry:\n\
  %hi_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 1\n\
  %hi0 = load atomic i32, ptr %hi_p acquire, align 4\n\
  %in_fast = icmp sge i32 %hi0, 0\n\
  br i1 %in_fast, label %lock_rem, label %clear_ta\n\
lock_rem:\n\
  call void @__zil_os_mu_lock(ptr @__zil_exec_mu)\n\
  %hi = load atomic i32, ptr %hi_p acquire, align 4\n\
  %in_heap = icmp sge i32 %hi, 0\n\
  br i1 %in_heap, label %do_rem, label %unlock\n\
do_rem:\n\
  %hi64 = sext i32 %hi to i64\n\
  call void @__zil_timer_remove_at_locked(i64 %hi64)\n\
  br label %unlock\n\
unlock:\n\
  call void @__zil_os_mu_unlock(ptr @__zil_exec_mu)\n\
  br label %clear_ta\n\
clear_ta:\n\
  %ta_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 2\n\
  store i32 0, ptr %ta_p\n\
  ret void\n\
}}\n\
define internal i32 @__zil_async_timer_pop_expired_locked(ptr %out_buf, i32 %max_n) {{\n\
entry:\n\
  %len0 = load i64, ptr @__zil_timer_len\n\
  %empty0 = icmp eq i64 %len0, 0\n\
  br i1 %empty0, label %ret_zero, label %start\n\
ret_zero:\n\
  ret i32 0\n\
start:\n\
  %now = call i64 @__zil_os_now_ns()\n\
  br label %loop\n\
loop:\n\
  %cnt = phi i32 [ 0, %start ], [ %cnt1, %pop ]\n\
  %full = icmp sge i32 %cnt, %max_n\n\
  br i1 %full, label %done, label %chk_len\n\
chk_len:\n\
  %len = load i64, ptr @__zil_timer_len\n\
  %has = icmp sgt i64 %len, 0\n\
  br i1 %has, label %chk_root, label %done\n\
chk_root:\n\
  %data = load ptr, ptr @__zil_timer_data\n\
  %root = load ptr, ptr %data\n\
  %dl_p = getelementptr inbounds %__zil_wait_node, ptr %root, i32 0, i32 9\n\
  %dl = load i64, ptr %dl_p\n\
  %exp = icmp ule i64 %dl, %now\n\
  br i1 %exp, label %pop, label %done\n\
pop:\n\
  %wp = getelementptr inbounds %__zil_wait_node, ptr %root, i32 0, i32 4\n\
  %w = load ptr, ptr %wp\n\
  call void @__zil_timer_remove_at_locked(i64 0)\n\
  %c64 = sext i32 %cnt to i64\n\
  %slot = getelementptr inbounds ptr, ptr %out_buf, i64 %c64\n\
  store ptr %w, ptr %slot\n\
  %cnt1 = add i32 %cnt, 1\n\
  br label %loop\n\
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
  call void @__zil_os_mu_lock(ptr @__zil_exec_mu)\n\
  %len = load i64, ptr @__zil_timer_len\n\
  %cap = load i64, ptr @__zil_timer_cap\n\
  %need_grow = icmp eq i64 %len, %cap\n\
  br i1 %need_grow, label %grow, label %insert\n\
grow:\n\
  %is0 = icmp eq i64 %cap, 0\n\
  %c2 = shl i64 %cap, 1\n\
  %ncap = select i1 %is0, i64 64, i64 %c2\n\
  %bytes = shl i64 %ncap, 3\n\
  %old_d = load ptr, ptr @__zil_timer_data\n\
  %new_d = call ptr @realloc(ptr %old_d, i64 %bytes)\n\
  %oom = icmp eq ptr %new_d, null\n\
  br i1 %oom, label %fail_oom, label %save_cap\n\
fail_oom:\n\
  call void @abort()\n\
  unreachable\n\
save_cap:\n\
  store ptr %new_d, ptr @__zil_timer_data\n\
  store i64 %ncap, ptr @__zil_timer_cap\n\
  br label %insert\n\
insert:\n\
  %data = load ptr, ptr @__zil_timer_data\n\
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
  store i64 %nlen, ptr @__zil_timer_len\n\
  call void @__zil_timer_sift_up(i64 %len)\n\
  %new_hi = load i32, ptr %hi_p\n\
  %is_earliest = icmp eq i32 %new_hi, 0\n\
  br i1 %is_earliest, label %wake_exec, label %unlock\n\
wake_exec:\n\
  call void @__zil_os_cv_broadcast(ptr @__zil_exec_cv)\n\
  br label %unlock\n\
unlock:\n\
  call void @__zil_os_mu_unlock(ptr @__zil_exec_mu)\n\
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
