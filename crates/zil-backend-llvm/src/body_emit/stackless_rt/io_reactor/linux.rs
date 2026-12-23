//! Linux x86_64 `epoll` (`EPOLLET`) + `eventfd` event-driven I/O reactor.
//!
//! Hot-path concurrency model:
//! - Lock-free 2-level direct `fd -> slot` lookup (`@__zil_io_fd_chunks`,
//!   `1024 × 1024 = 1,048,576` descriptors, 4 KiB per lazy chunk).
//! - Steady-state `async_io_arm`, `epoll_wait` dispatch, and `async_io_disarm`
//!   acquire ONLY the per-entry TTAS spinlock (`ep->entry_lock`), never the
//!   global table mutex `@__zil_io_mu`.
//! - `epoll_wait` drains up to `1,024` events per syscall and enqueues all
//!   newly ready wakers in a single FIFO batch via
//!   `@__zil_async_waker_wake_batch`.

use std::fmt::Write as _;

pub(super) fn emit_linux_reactor(out: &mut String, linkage: &str) {
    let _ = write!(
        out,
        "\n; Linux x86_64 struct epoll_event (12 bytes packed) represented as [3 x i32]:\n\
;   [0] = events (u32), [1] = data_lo (u32), [2] = data_hi (u32) on little-endian x86_64.\n\
;   data = (gen << 20) | slot_idx   (20-bit slot = 1,048,576 max; 44-bit epoch).\n\
@__zil_io_epfd = internal global i32 -1\n\
@__zil_io_evfd = internal global i32 -1\n\
@__zil_io_driver_held = internal global i32 0\n\
@__zil_io_driver_parked = internal global i32 0\n\
@__zil_io_fd_chunks = internal global [1024 x i64] zeroinitializer\n\
define internal void @__zil_io_wake_eventfd() {{\n\
entry:\n\
  %ev = load i32, ptr @__zil_io_evfd\n\
  %ok = icmp sge i32 %ev, 0\n\
  br i1 %ok, label %do_wr, label %done\n\
do_wr:\n\
  %rc = call i32 @eventfd_write(i32 %ev, i64 1)\n\
  ret void\n\
done:\n\
  ret void\n\
}}\n\
define internal i32 @__zil_io_fd_lookup_atomic(i64 %fd) {{\n\
entry:\n\
  %ok = icmp ult i64 %fd, 1048576\n\
  br i1 %ok, label %chk_ch, label %ret0\n\
chk_ch:\n\
  %ci = lshr i64 %fd, 10\n\
  %off = and i64 %fd, 1023\n\
  %cp = getelementptr inbounds [1024 x i64], ptr @__zil_io_fd_chunks, i64 0, i64 %ci\n\
  %ch_i = load atomic i64, ptr %cp acquire, align 8\n\
  %has = icmp ne i64 %ch_i, 0\n\
  br i1 %has, label %rd, label %ret0\n\
rd:\n\
  %ch = inttoptr i64 %ch_i to ptr\n\
  %sp = getelementptr inbounds i32, ptr %ch, i64 %off\n\
  %s1 = load atomic i32, ptr %sp acquire, align 4\n\
  ret i32 %s1\n\
ret0:\n\
  ret i32 0\n\
}}\n\
define internal i1 @__zil_io_fd_set_locked(i64 %fd, i32 %val) {{\n\
entry:\n\
  %ok = icmp ult i64 %fd, 1048576\n\
  br i1 %ok, label %chk_ch, label %ret_false\n\
chk_ch:\n\
  %ci = lshr i64 %fd, 10\n\
  %off = and i64 %fd, 1023\n\
  %cp = getelementptr inbounds [1024 x i64], ptr @__zil_io_fd_chunks, i64 0, i64 %ci\n\
  %ch_i = load atomic i64, ptr %cp acquire, align 8\n\
  %has = icmp ne i64 %ch_i, 0\n\
  br i1 %has, label %wr_existing, label %alloc_ch\n\
alloc_ch:\n\
  %nch = call ptr @calloc(i64 1024, i64 4)\n\
  %oom = icmp eq ptr %nch, null\n\
  br i1 %oom, label %ret_false, label %pub_ch\n\
pub_ch:\n\
  %nch_i = ptrtoint ptr %nch to i64\n\
  store atomic i64 %nch_i, ptr %cp release, align 8\n\
  br label %wr_new\n\
wr_existing:\n\
  %ech = inttoptr i64 %ch_i to ptr\n\
  br label %do_wr\n\
wr_new:\n\
  br label %do_wr\n\
do_wr:\n\
  %ch = phi ptr [ %ech, %wr_existing ], [ %nch, %wr_new ]\n\
  %sp = getelementptr inbounds i32, ptr %ch, i64 %off\n\
  store atomic i32 %val, ptr %sp release, align 4\n\
  ret i1 true\n\
ret_false:\n\
  ret i1 false\n\
}}\n\
define internal void @__zil_io_ensure_init() {{\n\
entry:\n\
  %s = load atomic i32, ptr @__zil_io_init_state acquire, align 4\n\
  %ready = icmp eq i32 %s, 2\n\
  br i1 %ready, label %done, label %try_init\n\
try_init:\n\
  %cas = cmpxchg ptr @__zil_io_init_state, i32 0, i32 1 acq_rel acquire\n\
  %won = extractvalue {{ i32, i1 }} %cas, 1\n\
  br i1 %won, label %do_init, label %spin\n\
spin:\n\
  call void @llvm.x86.sse2.pause()\n\
  %s2 = load atomic i32, ptr @__zil_io_init_state acquire, align 4\n\
  %done2 = icmp eq i32 %s2, 2\n\
  br i1 %done2, label %done, label %spin\n\
do_init:\n\
  call void @__zil_os_mu_init(ptr @__zil_io_mu)\n\
  ; EPOLL_CLOEXEC = 0x80000 (524288)\n\
  %ep = call i32 @epoll_create1(i32 524288)\n\
  store i32 %ep, ptr @__zil_io_epfd\n\
  ; EFD_NONBLOCK | EFD_CLOEXEC = 0x80800 (526336)\n\
  %ev = call i32 @eventfd(i32 0, i32 526336)\n\
  store i32 %ev, ptr @__zil_io_evfd\n\
  %ev_ok = icmp sge i32 %ev, 0\n\
  %ep_ok = icmp sge i32 %ep, 0\n\
  %both_ok = and i1 %ev_ok, %ep_ok\n\
  br i1 %both_ok, label %reg_ev, label %finish_init\n\
reg_ev:\n\
  %ev_st = alloca [3 x i32]\n\
  %ev_e = getelementptr inbounds [3 x i32], ptr %ev_st, i64 0, i64 0\n\
  %ev_d0 = getelementptr inbounds [3 x i32], ptr %ev_st, i64 0, i64 1\n\
  %ev_d1 = getelementptr inbounds [3 x i32], ptr %ev_st, i64 0, i64 2\n\
  ; Level-triggered EPOLLIN (1) on eventfd so no wake signal can ever be missed.\n\
  store i32 1, ptr %ev_e\n\
  ; Sentinel data = -1 (0xFFFFFFFF_FFFFFFFF) for eventfd wake\n\
  store i32 -1, ptr %ev_d0\n\
  store i32 -1, ptr %ev_d1\n\
  %rc_ctl = call i32 @epoll_ctl(i32 %ep, i32 1, i32 %ev, ptr %ev_st)\n\
  br label %finish_init\n\
finish_init:\n\
  store atomic i32 2, ptr @__zil_io_init_state release, align 4\n\
  ; Ensure M:N worker pool is running and wake an idle worker to drive epoll_wait.\n\
  call void @__zil_async_exec_ensure()\n\
  call void @__zil_async_pool_wake_sleepers(i1 false)\n\
  ret void\n\
done:\n\
  ret void\n\
}}\n\
define internal i1 @__zil_io_poll_once(i32 %wid, i32 %nw, i32 %timeout_ms, ptr %out_waker) {{\n\
entry:\n\
  %evs = alloca [1024 x [3 x i32]]\n\
  %wakes = alloca [2048 x ptr]\n\
  %ev_val = alloca i64\n\
  store ptr null, ptr %out_waker\n\
  %st = load atomic i32, ptr @__zil_io_init_state acquire, align 4\n\
  %init_ready = icmp eq i32 %st, 2\n\
  br i1 %init_ready, label %try_acquire, label %ret_false\n\
try_acquire:\n\
  %cas = cmpxchg ptr @__zil_io_driver_held, i32 0, i32 1 acq_rel monotonic\n\
  %won = extractvalue {{ i32, i1 }} %cas, 1\n\
  br i1 %won, label %got_driver, label %ret_false\n\
got_driver:\n\
  %is_block = icmp ne i32 %timeout_ms, 0\n\
  br i1 %is_block, label %enter_block, label %do_wait\n\
enter_block:\n\
  %__slp_inc = atomicrmw add ptr @__zil_exec_sleeping, i32 1 seq_cst, align 4\n\
  store atomic i32 1, ptr @__zil_io_driver_parked seq_cst, align 4\n\
  %any_v = call i1 @__zil_ws_any_work_visible(i32 %nw)\n\
  br i1 %any_v, label %abort_block, label %do_wait\n\
abort_block:\n\
  store atomic i32 0, ptr @__zil_io_driver_parked release, align 4\n\
  %__slp_ab = atomicrmw sub ptr @__zil_exec_sleeping, i32 1 seq_cst, align 4\n\
  store atomic i32 0, ptr @__zil_io_driver_held release, align 4\n\
  ret i1 true\n\
do_wait:\n\
  %ep = load i32, ptr @__zil_io_epfd\n\
  %evfd = load i32, ptr @__zil_io_evfd\n\
  %n = call i32 @epoll_wait(i32 %ep, ptr %evs, i32 1024, i32 %timeout_ms)\n\
  br i1 %is_block, label %leave_block, label %chk_n\n\
leave_block:\n\
  store atomic i32 0, ptr @__zil_io_driver_parked release, align 4\n\
  %__slp_dec = atomicrmw sub ptr @__zil_exec_sleeping, i32 1 seq_cst, align 4\n\
  br label %chk_n\n\
chk_n:\n\
  %pos = icmp sgt i32 %n, 0\n\
  br i1 %pos, label %ev_loop, label %release_none\n\
release_none:\n\
  store atomic i32 0, ptr @__zil_io_driver_held release, align 4\n\
  ret i1 true\n\
ev_loop:\n\
  %i = phi i32 [ 0, %chk_n ], [ %i1, %ev_next ]\n\
  %wn = phi i32 [ 0, %chk_n ], [ %wn_next, %ev_next ]\n\
  %more = icmp slt i32 %i, %n\n\
  br i1 %more, label %ev_body, label %dispatch_wake\n\
ev_body:\n\
  %i64 = sext i32 %i to i64\n\
  %mask_p = getelementptr inbounds [1024 x [3 x i32]], ptr %evs, i64 0, i64 %i64, i64 0\n\
  %d0_p = getelementptr inbounds [1024 x [3 x i32]], ptr %evs, i64 0, i64 %i64, i64 1\n\
  %d1_p = getelementptr inbounds [1024 x [3 x i32]], ptr %evs, i64 0, i64 %i64, i64 2\n\
  %rmask = load i32, ptr %mask_p\n\
  %dlo = load i32, ptr %d0_p\n\
  %dhi = load i32, ptr %d1_p\n\
  %dlo64 = zext i32 %dlo to i64\n\
  %dhi64 = zext i32 %dhi to i64\n\
  %dhi_sh = shl i64 %dhi64, 32\n\
  %data = or i64 %dlo64, %dhi_sh\n\
  %is_evfd = icmp eq i64 %data, -1\n\
  br i1 %is_evfd, label %drain_evfd, label %decode_slot\n\
drain_evfd:\n\
  %drc = call i32 @eventfd_read(i32 %evfd, ptr %ev_val)\n\
  br label %ev_next\n\
decode_slot:\n\
  %slot64 = and i64 %data, 1048575\n\
  %ev_gen = lshr i64 %data, 20\n\
  %slot32 = trunc i64 %slot64 to i32\n\
  %ep_ent = call ptr @__zil_io_slot_ptr_atomic(i32 %slot32)\n\
  %ep_ok = icmp ne ptr %ep_ent, null\n\
  br i1 %ep_ok, label %lock_ent, label %ev_next\n\
lock_ent:\n\
  call void @__zil_io_ent_lock(ptr %ep_ent)\n\
  %gn_p = getelementptr inbounds %__zil_io_entry, ptr %ep_ent, i32 0, i32 1\n\
  %cur_gen = load i64, ptr %gn_p\n\
  %cur_gen44 = and i64 %cur_gen, 17592186044415\n\
  %gen_eq = icmp eq i64 %cur_gen44, %ev_gen\n\
  br i1 %gen_eq, label %translate, label %unlock_skip\n\
translate:\n\
  ; EPOLLIN=1, EPOLLOUT=4, EPOLLERR=8, EPOLLHUP=16, EPOLLRDHUP=8192\n\
  %b_in = and i32 %rmask, 1\n\
  %has_in = icmp ne i32 %b_in, 0\n\
  %b_out = and i32 %rmask, 4\n\
  %has_out = icmp ne i32 %b_out, 0\n\
  %b_err = and i32 %rmask, 8\n\
  %has_err = icmp ne i32 %b_err, 0\n\
  %b_hup = and i32 %rmask, 8208\n\
  %has_hup = icmp ne i32 %b_hup, 0\n\
  %m_in = select i1 %has_in, i32 1, i32 0\n\
  %m_out = select i1 %has_out, i32 2, i32 0\n\
  %m_err = select i1 %has_err, i32 4, i32 0\n\
  %m_hup = select i1 %has_hup, i32 8, i32 0\n\
  %m0 = or i32 %m_in, %m_out\n\
  %m1 = or i32 %m0, %m_err\n\
  %ready = or i32 %m1, %m_hup\n\
  %eh = or i1 %has_err, %has_hup\n\
  %fire_r = or i1 %has_in, %eh\n\
  %fire_w = or i1 %has_out, %eh\n\
  br i1 %fire_r, label %do_read, label %chk_write\n\
do_read:\n\
  %rw_p = getelementptr inbounds %__zil_io_entry, ptr %ep_ent, i32 0, i32 2\n\
  %rn_p = getelementptr inbounds %__zil_io_entry, ptr %ep_ent, i32 0, i32 3\n\
  %rw = load ptr, ptr %rw_p\n\
  %rn = load ptr, ptr %rn_p\n\
  %has_rw = icmp ne ptr %rw, null\n\
  br i1 %has_rw, label %wake_r, label %latch_r\n\
latch_r:\n\
  %rr_p = getelementptr inbounds %__zil_io_entry, ptr %ep_ent, i32 0, i32 6\n\
  %old_rr = load i32, ptr %rr_p\n\
  %new_rr = or i32 %old_rr, %ready\n\
  store i32 %new_rr, ptr %rr_p\n\
  br label %chk_write\n\
wake_r:\n\
  store ptr null, ptr %rw_p\n\
  store ptr null, ptr %rn_p\n\
  %ww_p0 = getelementptr inbounds %__zil_io_entry, ptr %ep_ent, i32 0, i32 4\n\
  %wn_p0 = getelementptr inbounds %__zil_io_entry, ptr %ep_ent, i32 0, i32 5\n\
  %wn0 = load ptr, ptr %wn_p0\n\
  %same_n = icmp eq ptr %wn0, %rn\n\
  br i1 %same_n, label %clr_w_alias, label %store_r_res\n\
clr_w_alias:\n\
  store ptr null, ptr %ww_p0\n\
  store ptr null, ptr %wn_p0\n\
  br label %store_r_res\n\
store_r_res:\n\
  call void @__zil_async_waker_pin(ptr %rw)\n\
  %rdl_p = getelementptr inbounds %__zil_wait_node, ptr %rn, i32 0, i32 9\n\
  %r64 = zext i32 %ready to i64\n\
  store i64 %r64, ptr %rdl_p\n\
  %rsl_p = getelementptr inbounds %__zil_wait_node, ptr %rn, i32 0, i32 3\n\
  store atomic i32 0, ptr %rsl_p release, align 4\n\
  %wn64 = sext i32 %wn to i64\n\
  %wslot = getelementptr inbounds [2048 x ptr], ptr %wakes, i64 0, i64 %wn64\n\
  store ptr %rw, ptr %wslot\n\
  %wn_r = add i32 %wn, 1\n\
  br label %chk_write\n\
chk_write:\n\
  %wn_mid = phi i32 [ %wn, %translate ], [ %wn, %latch_r ], [ %wn_r, %store_r_res ]\n\
  br i1 %fire_w, label %do_write, label %unlock_done\n\
do_write:\n\
  %ww_p = getelementptr inbounds %__zil_io_entry, ptr %ep_ent, i32 0, i32 4\n\
  %wn_p = getelementptr inbounds %__zil_io_entry, ptr %ep_ent, i32 0, i32 5\n\
  %ww = load ptr, ptr %ww_p\n\
  %wnode = load ptr, ptr %wn_p\n\
  %has_ww = icmp ne ptr %ww, null\n\
  br i1 %has_ww, label %wake_w, label %latch_w\n\
latch_w:\n\
  %wr_p = getelementptr inbounds %__zil_io_entry, ptr %ep_ent, i32 0, i32 7\n\
  %old_wr = load i32, ptr %wr_p\n\
  %new_wr = or i32 %old_wr, %ready\n\
  store i32 %new_wr, ptr %wr_p\n\
  br label %unlock_done\n\
wake_w:\n\
  store ptr null, ptr %ww_p\n\
  store ptr null, ptr %wn_p\n\
  %rw_p1 = getelementptr inbounds %__zil_io_entry, ptr %ep_ent, i32 0, i32 2\n\
  %rn_p1 = getelementptr inbounds %__zil_io_entry, ptr %ep_ent, i32 0, i32 3\n\
  %rn1 = load ptr, ptr %rn_p1\n\
  %same_n1 = icmp eq ptr %rn1, %wnode\n\
  br i1 %same_n1, label %clr_r_alias, label %store_w_res\n\
clr_r_alias:\n\
  store ptr null, ptr %rw_p1\n\
  store ptr null, ptr %rn_p1\n\
  br label %store_w_res\n\
store_w_res:\n\
  call void @__zil_async_waker_pin(ptr %ww)\n\
  %wdl_p = getelementptr inbounds %__zil_wait_node, ptr %wnode, i32 0, i32 9\n\
  %w64 = zext i32 %ready to i64\n\
  store i64 %w64, ptr %wdl_p\n\
  %wsl_p = getelementptr inbounds %__zil_wait_node, ptr %wnode, i32 0, i32 3\n\
  store atomic i32 0, ptr %wsl_p release, align 4\n\
  %wnm64 = sext i32 %wn_mid to i64\n\
  %wslot2 = getelementptr inbounds [2048 x ptr], ptr %wakes, i64 0, i64 %wnm64\n\
  store ptr %ww, ptr %wslot2\n\
  %wn_w = add i32 %wn_mid, 1\n\
  br label %unlock_done\n\
unlock_skip:\n\
  call void @__zil_io_ent_unlock(ptr %ep_ent)\n\
  br label %ev_next\n\
unlock_done:\n\
  %wn_ent = phi i32 [ %wn_mid, %chk_write ], [ %wn_mid, %latch_w ], [ %wn_w, %store_w_res ]\n\
  call void @__zil_io_ent_unlock(ptr %ep_ent)\n\
  br label %ev_next\n\
ev_next:\n\
  %wn_next = phi i32 [ %wn, %drain_evfd ], [ %wn, %decode_slot ], [ %wn, %unlock_skip ], [ %wn_ent, %unlock_done ]\n\
  %i1 = add i32 %i, 1\n\
  br label %ev_loop\n\
dispatch_wake:\n\
  store atomic i32 0, ptr @__zil_io_driver_held release, align 4\n\
  %has_w = icmp sgt i32 %wn, 0\n\
  br i1 %has_w, label %do_batch_wake, label %ret_true\n\
do_batch_wake:\n\
  %first_w = call ptr @__zil_async_waker_wake_batch_local(i32 %wid, ptr %wakes, i32 %wn)\n\
  store ptr %first_w, ptr %out_waker\n\
  ret i1 true\n\
ret_true:\n\
  ret i1 true\n\
ret_false:\n\
  ret i1 false\n\
}}\n\
define {linkage}i32 @__zil_async_io_arm(ptr %node, i64 %fd, i32 %events, ptr %cancel_ptr, ptr %out_ready) {{\n\
entry:\n\
  call void @__zil_async_node_disarm(ptr %node)\n\
  %has_c = icmp ne ptr %cancel_ptr, null\n\
  br i1 %has_c, label %chk_c, label %chk_fd\n\
chk_c:\n\
  %cv = load atomic i32, ptr %cancel_ptr acquire, align 4\n\
  %is_c = icmp ne i32 %cv, 0\n\
  br i1 %is_c, label %ret_canc, label %chk_fd\n\
chk_fd:\n\
  %bad_fd = icmp uge i64 %fd, 1048576\n\
  %want = and i32 %events, 3\n\
  %bad_ev = icmp eq i32 %want, 0\n\
  %bad = or i1 %bad_fd, %bad_ev\n\
  br i1 %bad, label %ret_err, label %do_arm\n\
do_arm:\n\
  call void @__zil_io_ensure_init()\n\
  %w = call ptr @__zil_async_cur_waker()\n\
  br label %fast_try\n\
fast_try:\n\
  %s1 = call i32 @__zil_io_fd_lookup_atomic(i64 %fd)\n\
  %has_s1 = icmp sgt i32 %s1, 0\n\
  br i1 %has_s1, label %fast_lock, label %slow_register\n\
fast_lock:\n\
  %fidx = sub i32 %s1, 1\n\
  %fep = call ptr @__zil_io_slot_ptr_atomic(i32 %fidx)\n\
  %fep_ok = icmp ne ptr %fep, null\n\
  br i1 %fep_ok, label %fast_verify, label %slow_register\n\
fast_verify:\n\
  call void @__zil_io_ent_lock(ptr %fep)\n\
  %ffd_p = getelementptr inbounds %__zil_io_entry, ptr %fep, i32 0, i32 0\n\
  %fin_p = getelementptr inbounds %__zil_io_entry, ptr %fep, i32 0, i32 8\n\
  %ffd = load i64, ptr %ffd_p\n\
  %fin = load i32, ptr %fin_p\n\
  %fd_ok = icmp eq i64 %ffd, %fd\n\
  %in_ok = icmp ne i32 %fin, 0\n\
  %match_ok = and i1 %fd_ok, %in_ok\n\
  br i1 %match_ok, label %fast_chk_latched, label %fast_mismatch\n\
fast_mismatch:\n\
  call void @__zil_io_ent_unlock(ptr %fep)\n\
  br label %slow_register\n\
fast_chk_latched:\n\
  %fwant_r0 = and i32 %want, 1\n\
  %fdo_r0 = icmp ne i32 %fwant_r0, 0\n\
  br i1 %fdo_r0, label %fchk_lr, label %fchk_lw\n\
fchk_lr:\n\
  %frr_p = getelementptr inbounds %__zil_io_entry, ptr %fep, i32 0, i32 6\n\
  %flr = load i32, ptr %frr_p\n\
  %fhas_lr = icmp ne i32 %flr, 0\n\
  br i1 %fhas_lr, label %ftake_lr, label %fchk_lw\n\
ftake_lr:\n\
  store i32 0, ptr %frr_p\n\
  call void @__zil_io_ent_unlock(ptr %fep)\n\
  store i32 %flr, ptr %out_ready\n\
  ret i32 0\n\
fchk_lw:\n\
  %fwant_w0 = and i32 %want, 2\n\
  %fdo_w0 = icmp ne i32 %fwant_w0, 0\n\
  br i1 %fdo_w0, label %fchk_lw2, label %finstall\n\
fchk_lw2:\n\
  %fwr_p = getelementptr inbounds %__zil_io_entry, ptr %fep, i32 0, i32 7\n\
  %flw = load i32, ptr %fwr_p\n\
  %fhas_lw = icmp ne i32 %flw, 0\n\
  br i1 %fhas_lw, label %ftake_lw, label %finstall\n\
ftake_lw:\n\
  store i32 0, ptr %fwr_p\n\
  call void @__zil_io_ent_unlock(ptr %fep)\n\
  store i32 %flw, ptr %out_ready\n\
  ret i32 0\n\
finstall:\n\
  %fset_r_c = icmp ne i32 %fwant_r0, 0\n\
  br i1 %fset_r_c, label %fset_r, label %fchk_set_w\n\
fset_r:\n\
  %frw_p = getelementptr inbounds %__zil_io_entry, ptr %fep, i32 0, i32 2\n\
  %frn_p = getelementptr inbounds %__zil_io_entry, ptr %fep, i32 0, i32 3\n\
  store ptr %w, ptr %frw_p\n\
  store ptr %node, ptr %frn_p\n\
  br label %fchk_set_w\n\
fchk_set_w:\n\
  %fset_w_c = icmp ne i32 %fwant_w0, 0\n\
  br i1 %fset_w_c, label %fset_w, label %ffinish\n\
fset_w:\n\
  %fww_p = getelementptr inbounds %__zil_io_entry, ptr %fep, i32 0, i32 4\n\
  %fwn_p = getelementptr inbounds %__zil_io_entry, ptr %fep, i32 0, i32 5\n\
  store ptr %w, ptr %fww_p\n\
  store ptr %node, ptr %fwn_p\n\
  br label %ffinish\n\
ffinish:\n\
  %fgn_p = getelementptr inbounds %__zil_io_entry, ptr %fep, i32 0, i32 1\n\
  %fgen = load i64, ptr %fgn_p\n\
  %fdl_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 9\n\
  store i64 %fgen, ptr %fdl_p\n\
  %fsl_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 3\n\
  store atomic i32 %s1, ptr %fsl_p release, align 4\n\
  call void @__zil_io_ent_unlock(ptr %fep)\n\
  ret i32 1\n\
slow_register:\n\
  call void @__zil_os_mu_lock(ptr @__zil_io_mu)\n\
  %s1_chk = call i32 @__zil_io_fd_lookup_atomic(i64 %fd)\n\
  %already = icmp sgt i32 %s1_chk, 0\n\
  br i1 %already, label %slow_retry_fast, label %alloc_ent\n\
slow_retry_fast:\n\
  call void @__zil_os_mu_unlock(ptr @__zil_io_mu)\n\
  br label %fast_try\n\
alloc_ent:\n\
  %idx = call i32 @__zil_io_alloc_slot_locked(i64 %fd)\n\
  %alloc_fail = icmp slt i32 %idx, 0\n\
  br i1 %alloc_fail, label %unlock_err, label %reg_epoll\n\
reg_epoll:\n\
  %ep = call ptr @__zil_io_slot_ptr_atomic(i32 %idx)\n\
  call void @__zil_io_ent_lock(ptr %ep)\n\
  %gn_p0 = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 1\n\
  %gen0 = load i64, ptr %gn_p0\n\
  %gsh = shl i64 %gen0, 20\n\
  %idx64 = zext i32 %idx to i64\n\
  %idata = or i64 %gsh, %idx64\n\
  %ilo = trunc i64 %idata to i32\n\
  %ihi64 = lshr i64 %idata, 32\n\
  %ihi = trunc i64 %ihi64 to i32\n\
  %ev_st = alloca [3 x i32]\n\
  %ev_e = getelementptr inbounds [3 x i32], ptr %ev_st, i64 0, i64 0\n\
  %ev_d0 = getelementptr inbounds [3 x i32], ptr %ev_st, i64 0, i64 1\n\
  %ev_d1 = getelementptr inbounds [3 x i32], ptr %ev_st, i64 0, i64 2\n\
  ; EPOLLIN(1) | EPOLLOUT(4) | EPOLLRDHUP(8192) | EPOLLET(-2147483648) = -2147475451\n\
  store i32 -2147475451, ptr %ev_e\n\
  store i32 %ilo, ptr %ev_d0\n\
  store i32 %ihi, ptr %ev_d1\n\
  %epfd = load i32, ptr @__zil_io_epfd\n\
  %fd32 = trunc i64 %fd to i32\n\
  %rc_add = call i32 @epoll_ctl(i32 %epfd, i32 1, i32 %fd32, ptr %ev_st)\n\
  %add_ok = icmp eq i32 %rc_add, 0\n\
  br i1 %add_ok, label %publish_fd, label %add_fail\n\
publish_fd:\n\
  %slot1 = add i32 %idx, 1\n\
  %set_ok = call i1 @__zil_io_fd_set_locked(i64 %fd, i32 %slot1)\n\
  br i1 %set_ok, label %slow_install, label %pub_fail\n\
pub_fail:\n\
  %rc_del = call i32 @epoll_ctl(i32 %epfd, i32 2, i32 %fd32, ptr null)\n\
  br label %add_fail\n\
add_fail:\n\
  %fd_p_f = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 0\n\
  %gen_f1 = add i64 %gen0, 1\n\
  store i64 -1, ptr %fd_p_f\n\
  store i64 %gen_f1, ptr %gn_p0\n\
  call void @__zil_io_ent_unlock(ptr %ep)\n\
  call void @__zil_io_push_free_locked(i32 %idx)\n\
  br label %unlock_err\n\
slow_install:\n\
  %in_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 8\n\
  store i32 1, ptr %in_p\n\
  %want_r = and i32 %want, 1\n\
  %do_r = icmp ne i32 %want_r, 0\n\
  br i1 %do_r, label %set_r, label %chk_set_w\n\
set_r:\n\
  %rw_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 2\n\
  %rn_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 3\n\
  store ptr %w, ptr %rw_p\n\
  store ptr %node, ptr %rn_p\n\
  br label %chk_set_w\n\
chk_set_w:\n\
  %want_w = and i32 %want, 2\n\
  %do_w = icmp ne i32 %want_w, 0\n\
  br i1 %do_w, label %set_w, label %finish_arm\n\
set_w:\n\
  %ww_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 4\n\
  %wn_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 5\n\
  store ptr %w, ptr %ww_p\n\
  store ptr %node, ptr %wn_p\n\
  br label %finish_arm\n\
finish_arm:\n\
  %dl_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 9\n\
  store i64 %gen0, ptr %dl_p\n\
  %sl_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 3\n\
  store atomic i32 %slot1, ptr %sl_p release, align 4\n\
  call void @__zil_io_ent_unlock(ptr %ep)\n\
  call void @__zil_os_mu_unlock(ptr @__zil_io_mu)\n\
  ret i32 1\n\
unlock_err:\n\
  call void @__zil_os_mu_unlock(ptr @__zil_io_mu)\n\
  br label %ret_err\n\
ret_err:\n\
  store i32 -1, ptr %out_ready\n\
  ret i32 0\n\
ret_canc:\n\
  ret i32 2\n\
}}\n\
define {linkage}void @__zil_async_io_close(i64 %fd) {{\n\
entry:\n\
  %s = load atomic i32, ptr @__zil_io_init_state acquire, align 4\n\
  %ready = icmp eq i32 %s, 2\n\
  br i1 %ready, label %chk_fd, label %done\n\
chk_fd:\n\
  %ok = icmp ult i64 %fd, 1048576\n\
  br i1 %ok, label %fast_chk, label %done\n\
fast_chk:\n\
  %s1_fast = call i32 @__zil_io_fd_lookup_atomic(i64 %fd)\n\
  %reg_fast = icmp sgt i32 %s1_fast, 0\n\
  br i1 %reg_fast, label %do_close, label %done\n\
do_close:\n\
  call void @__zil_os_mu_lock(ptr @__zil_io_mu)\n\
  %s1 = call i32 @__zil_io_fd_lookup_atomic(i64 %fd)\n\
  %miss = icmp sle i32 %s1, 0\n\
  br i1 %miss, label %unlock_done, label %found\n\
found:\n\
  %__clr_ok = call i1 @__zil_io_fd_set_locked(i64 %fd, i32 0)\n\
  %idx = sub i32 %s1, 1\n\
  %ep = call ptr @__zil_io_slot_ptr_atomic(i32 %idx)\n\
  call void @__zil_io_ent_lock(ptr %ep)\n\
  %rw_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 2\n\
  %rn_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 3\n\
  %ww_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 4\n\
  %wn_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 5\n\
  %rw = load ptr, ptr %rw_p\n\
  %rn = load ptr, ptr %rn_p\n\
  %ww = load ptr, ptr %ww_p\n\
  %wn = load ptr, ptr %wn_p\n\
  %w_r_pin = icmp ne ptr %rw, null\n\
  br i1 %w_r_pin, label %pin_rw, label %chk_pin_ww\n\
pin_rw:\n\
  call void @__zil_async_waker_pin(ptr %rw)\n\
  br label %chk_pin_ww\n\
chk_pin_ww:\n\
  %w_w_pin = icmp ne ptr %ww, null\n\
  %diff_w_pin = icmp ne ptr %ww, %rw\n\
  %do_pin_ww = and i1 %w_w_pin, %diff_w_pin\n\
  br i1 %do_pin_ww, label %pin_ww, label %chk_rn\n\
pin_ww:\n\
  call void @__zil_async_waker_pin(ptr %ww)\n\
  br label %chk_rn\n\
chk_rn:\n\
  %has_rn = icmp ne ptr %rn, null\n\
  br i1 %has_rn, label %mark_rn, label %chk_wn\n\
mark_rn:\n\
  %rdl = getelementptr inbounds %__zil_wait_node, ptr %rn, i32 0, i32 9\n\
  store i64 8, ptr %rdl\n\
  %rsl = getelementptr inbounds %__zil_wait_node, ptr %rn, i32 0, i32 3\n\
  store atomic i32 0, ptr %rsl release, align 4\n\
  br label %chk_wn\n\
chk_wn:\n\
  %has_wn = icmp ne ptr %wn, null\n\
  %diff_n = icmp ne ptr %wn, %rn\n\
  %do_wn = and i1 %has_wn, %diff_n\n\
  br i1 %do_wn, label %mark_wn, label %del_ep\n\
mark_wn:\n\
  %wdl = getelementptr inbounds %__zil_wait_node, ptr %wn, i32 0, i32 9\n\
  store i64 8, ptr %wdl\n\
  %wsl = getelementptr inbounds %__zil_wait_node, ptr %wn, i32 0, i32 3\n\
  store atomic i32 0, ptr %wsl release, align 4\n\
  br label %del_ep\n\
del_ep:\n\
  %epfd = load i32, ptr @__zil_io_epfd\n\
  %fd32 = trunc i64 %fd to i32\n\
  %drc = call i32 @epoll_ctl(i32 %epfd, i32 2, i32 %fd32, ptr null)\n\
  %fd_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 0\n\
  %gn_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 1\n\
  %rr_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 6\n\
  %wr_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 7\n\
  %in_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 8\n\
  %g = load i64, ptr %gn_p\n\
  %g1 = add i64 %g, 1\n\
  store i64 -1, ptr %fd_p\n\
  store i64 %g1, ptr %gn_p\n\
  store ptr null, ptr %rw_p\n\
  store ptr null, ptr %rn_p\n\
  store ptr null, ptr %ww_p\n\
  store ptr null, ptr %wn_p\n\
  store i32 0, ptr %rr_p\n\
  store i32 0, ptr %wr_p\n\
  store i32 0, ptr %in_p\n\
  call void @__zil_io_ent_unlock(ptr %ep)\n\
  call void @__zil_io_push_free_locked(i32 %idx)\n\
  call void @__zil_os_mu_unlock(ptr @__zil_io_mu)\n\
  %w_r = icmp ne ptr %rw, null\n\
  br i1 %w_r, label %do_wr, label %chk_ww\n\
do_wr:\n\
  call void @__zil_async_waker_wake(ptr %rw)\n\
  call void @__zil_async_waker_unpin(ptr %rw)\n\
  br label %chk_ww\n\
chk_ww:\n\
  %w_w = icmp ne ptr %ww, null\n\
  %diff_w = icmp ne ptr %ww, %rw\n\
  %do_ww = and i1 %w_w, %diff_w\n\
  br i1 %do_ww, label %do_wake_w, label %done\n\
do_wake_w:\n\
  call void @__zil_async_waker_wake(ptr %ww)\n\
  call void @__zil_async_waker_unpin(ptr %ww)\n\
  ret void\n\
unlock_done:\n\
  call void @__zil_os_mu_unlock(ptr @__zil_io_mu)\n\
  ret void\n\
done:\n\
  ret void\n\
}}\n"
    );
}
