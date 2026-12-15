//! Event-driven non-blocking async I/O reactor (`__zil_async_io_arm`,
//! `__zil_async_io_poll`, `__zil_async_io_disarm`, `__zil_async_io_close`).
//!
//! Emitted ONLY when `CodegenReachability::uses_async_io` is true so non-I/O,
//! bare-metal, and no-heap builds incur zero code-size or runtime overhead
//! (`spec/async.md §10.2–§10.4`).
//!
//! Platform backends:
//! - **Linux x86_64**: persistent edge-triggered `epoll` (`EPOLLET | EPOLLIN |
//!   EPOLLOUT | EPOLLRDHUP`) + `eventfd` cross-thread wake + latched readiness
//!   bits so keep-alive sockets pay zero `epoll_ctl` syscalls after first wait
//!   and never lose an edge between `EAGAIN` and park.
//! - **Windows x64**: non-blocking Winsock2 `WSAPoll` event loop with a
//!   loopback UDP wake socket (`127.0.0.1:0`) for zero-busy-wait immediate
//!   wakeup on arm/close.
//!
//! Quiescence & stale-wake safety (`spec/async.md §6–§7`):
//! - Each reactor entry carries a monotonic 64-bit `gen` (packed into
//!   `epoll_event.data` on Linux and snapshotted before `WSAPoll` on Windows).
//!   `__zil_async_io_close(fd)` bumps `gen` and removes the entry before OS
//!   `close(fd)`/`closesocket(s)`, rejecting any late kernel event for a
//!   closed or reused descriptor.
//! - `__zil_async_io_disarm(node)` (invoked from `__zil_async_node_disarm` on
//!   `select` loser cancellation, `Task.cancel()`, and frame drop) has a
//!   zero-lock atomic fast path when `node->io_slot_1 == 0`, and synchronously
//!   detaches `node` under `@__zil_io_mu` when still armed, guaranteeing the
//!   reactor never touches a freed frame or waker.
//!
//! Layout of `%__zil_io_entry` (80 bytes):
//!   0: i64 fd            (-1 when free)
//!   1: i64 gen           (monotonic generation / epoch)
//!   2: ptr read_waker    (%__zil_waker*)
//!   3: ptr read_node     (%__zil_wait_node*)
//!   4: ptr write_waker   (%__zil_waker*)
//!   5: ptr write_node    (%__zil_wait_node*)
//!   6: i32 read_ready    (latched ready bits: 1=READ, 4=ERR, 8=HUP)
//!   7: i32 write_ready   (latched ready bits: 2=WRITE, 4=ERR, 8=HUP)
//!   8: i32 in_reactor    (0=not registered, 1=active in epoll/WSAPoll)
//!   9: i32 next_bucket   (fd hash-chain next index, -1=end)
//!  10: i32 next_free     (free-list next index, -1=end)
//!  11: i32 _pad

use std::fmt::Write as _;

pub(super) fn emit_decls(out: &mut String) {
    out.push_str("declare i32 @__zil_async_io_arm(ptr, i64, i32, ptr, ptr)\n");
    out.push_str("declare i32 @__zil_async_io_poll(ptr, ptr, ptr)\n");
    out.push_str("declare void @__zil_async_io_disarm(ptr)\n");
    out.push_str("declare void @__zil_async_io_close(i64)\n");
}

pub(super) fn emit_defs(out: &mut String, linkage: &str, is_windows: bool) {
    emit_shared_types_and_table(out);
    if is_windows {
        emit_windows_reactor(out, linkage);
    } else {
        emit_linux_reactor(out, linkage);
    }
    emit_shared_poll_and_disarm(out, linkage);
}

fn emit_shared_types_and_table(out: &mut String) {
    out.push_str(
        "\n%__zil_io_entry = type { i64, i64, ptr, ptr, ptr, ptr, i32, i32, i32, i32, i32, i32 }\n\
@__zil_io_init_state = internal global i32 0\n\
@__zil_io_mu = internal global [8 x i64] zeroinitializer\n\
@__zil_io_entries = internal global ptr null\n\
@__zil_io_buckets = internal global ptr null\n\
@__zil_io_alloc_cur = internal global i32 0\n\
@__zil_io_free_head = internal global i32 -1\n\
define internal i32 @__zil_io_bucket_idx(i64 %fd) {\n\
entry:\n\
  %s1 = lshr i64 %fd, 6\n\
  %s2 = lshr i64 %fd, 12\n\
  %x1 = xor i64 %fd, %s1\n\
  %x2 = xor i64 %x1, %s2\n\
  %m = and i64 %x2, 4095\n\
  %idx = trunc i64 %m to i32\n\
  ret i32 %idx\n\
}\n\
define internal i32 @__zil_io_find_locked(i64 %fd) {\n\
entry:\n\
  %bks = load ptr, ptr @__zil_io_buckets\n\
  %ents = load ptr, ptr @__zil_io_entries\n\
  %bi = call i32 @__zil_io_bucket_idx(i64 %fd)\n\
  %bi64 = sext i32 %bi to i64\n\
  %bp = getelementptr inbounds i32, ptr %bks, i64 %bi64\n\
  %head = load i32, ptr %bp\n\
  br label %loop\n\
loop:\n\
  %cur = phi i32 [ %head, %entry ], [ %nxt, %step ]\n\
  %end = icmp slt i32 %cur, 0\n\
  br i1 %end, label %not_found, label %chk\n\
chk:\n\
  %c64 = sext i32 %cur to i64\n\
  %ep = getelementptr inbounds %__zil_io_entry, ptr %ents, i64 %c64\n\
  %fp = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 0\n\
  %efd = load i64, ptr %fp\n\
  %hit = icmp eq i64 %efd, %fd\n\
  br i1 %hit, label %found, label %step\n\
step:\n\
  %np = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 9\n\
  %nxt = load i32, ptr %np\n\
  br label %loop\n\
found:\n\
  ret i32 %cur\n\
not_found:\n\
  ret i32 -1\n\
}\n\
define internal i32 @__zil_io_alloc_locked(i64 %fd) {\n\
entry:\n\
  %ents = load ptr, ptr @__zil_io_entries\n\
  %bks = load ptr, ptr @__zil_io_buckets\n\
  %fh = load i32, ptr @__zil_io_free_head\n\
  %has_free = icmp sge i32 %fh, 0\n\
  br i1 %has_free, label %pop_free, label %bump\n\
pop_free:\n\
  %fh64 = sext i32 %fh to i64\n\
  %fep = getelementptr inbounds %__zil_io_entry, ptr %ents, i64 %fh64\n\
  %fnp = getelementptr inbounds %__zil_io_entry, ptr %fep, i32 0, i32 10\n\
  %fnxt = load i32, ptr %fnp\n\
  store i32 %fnxt, ptr @__zil_io_free_head\n\
  br label %init_slot\n\
bump:\n\
  %cur = load i32, ptr @__zil_io_alloc_cur\n\
  %full = icmp sge i32 %cur, 16384\n\
  br i1 %full, label %oom, label %take_bump\n\
take_bump:\n\
  %cur1 = add i32 %cur, 1\n\
  store i32 %cur1, ptr @__zil_io_alloc_cur\n\
  br label %init_slot\n\
init_slot:\n\
  %idx = phi i32 [ %fh, %pop_free ], [ %cur, %take_bump ]\n\
  %idx64 = sext i32 %idx to i64\n\
  %ep = getelementptr inbounds %__zil_io_entry, ptr %ents, i64 %idx64\n\
  %fd_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 0\n\
  %gn_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 1\n\
  %rw_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 2\n\
  %rn_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 3\n\
  %ww_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 4\n\
  %wn_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 5\n\
  %rr_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 6\n\
  %wr_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 7\n\
  %in_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 8\n\
  %nb_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 9\n\
  %nf_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 10\n\
  %old_gen = load i64, ptr %gn_p\n\
  %new_gen = add i64 %old_gen, 1\n\
  store i64 %fd, ptr %fd_p\n\
  store i64 %new_gen, ptr %gn_p\n\
  store ptr null, ptr %rw_p\n\
  store ptr null, ptr %rn_p\n\
  store ptr null, ptr %ww_p\n\
  store ptr null, ptr %wn_p\n\
  store i32 0, ptr %rr_p\n\
  store i32 0, ptr %wr_p\n\
  store i32 0, ptr %in_p\n\
  store i32 -1, ptr %nf_p\n\
  %bi = call i32 @__zil_io_bucket_idx(i64 %fd)\n\
  %bi64 = sext i32 %bi to i64\n\
  %bp = getelementptr inbounds i32, ptr %bks, i64 %bi64\n\
  %old_hd = load i32, ptr %bp\n\
  store i32 %old_hd, ptr %nb_p\n\
  store i32 %idx, ptr %bp\n\
  ret i32 %idx\n\
oom:\n\
  ret i32 -1\n\
}\n\
define internal i32 @__zil_io_remove_locked(i64 %fd) {\n\
entry:\n\
  %bks = load ptr, ptr @__zil_io_buckets\n\
  %ents = load ptr, ptr @__zil_io_entries\n\
  %bi = call i32 @__zil_io_bucket_idx(i64 %fd)\n\
  %bi64 = sext i32 %bi to i64\n\
  %bp = getelementptr inbounds i32, ptr %bks, i64 %bi64\n\
  %head = load i32, ptr %bp\n\
  br label %loop\n\
loop:\n\
  %cur = phi i32 [ %head, %entry ], [ %nxt, %step ]\n\
  %prev = phi i32 [ -1, %entry ], [ %cur, %step ]\n\
  %end = icmp slt i32 %cur, 0\n\
  br i1 %end, label %not_found, label %chk\n\
chk:\n\
  %c64 = sext i32 %cur to i64\n\
  %ep = getelementptr inbounds %__zil_io_entry, ptr %ents, i64 %c64\n\
  %fp = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 0\n\
  %efd = load i64, ptr %fp\n\
  %hit = icmp eq i64 %efd, %fd\n\
  br i1 %hit, label %unlink, label %step\n\
step:\n\
  %np = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 9\n\
  %nxt = load i32, ptr %np\n\
  br label %loop\n\
unlink:\n\
  %unp = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 9\n\
  %unxt = load i32, ptr %unp\n\
  %is_hd = icmp slt i32 %prev, 0\n\
  br i1 %is_hd, label %fix_hd, label %fix_prev\n\
fix_hd:\n\
  store i32 %unxt, ptr %bp\n\
  br label %ret_hit\n\
fix_prev:\n\
  %p64 = sext i32 %prev to i64\n\
  %pep = getelementptr inbounds %__zil_io_entry, ptr %ents, i64 %p64\n\
  %pnp = getelementptr inbounds %__zil_io_entry, ptr %pep, i32 0, i32 9\n\
  store i32 %unxt, ptr %pnp\n\
  br label %ret_hit\n\
ret_hit:\n\
  store i32 -1, ptr %unp\n\
  ret i32 %cur\n\
not_found:\n\
  ret i32 -1\n\
}\n\
define internal void @__zil_io_release_slot_locked(i32 %idx) {\n\
entry:\n\
  %ents = load ptr, ptr @__zil_io_entries\n\
  %idx64 = sext i32 %idx to i64\n\
  %ep = getelementptr inbounds %__zil_io_entry, ptr %ents, i64 %idx64\n\
  %fd_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 0\n\
  %gn_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 1\n\
  %rw_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 2\n\
  %rn_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 3\n\
  %ww_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 4\n\
  %wn_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 5\n\
  %rr_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 6\n\
  %wr_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 7\n\
  %in_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 8\n\
  %nf_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 10\n\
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
  %fh = load i32, ptr @__zil_io_free_head\n\
  store i32 %fh, ptr %nf_p\n\
  store i32 %idx, ptr @__zil_io_free_head\n\
  ret void\n\
}\n\
define internal void @__zil_io_init_tables() {\n\
entry:\n\
  call void @__zil_os_mu_init(ptr @__zil_io_mu)\n\
  %ents = call ptr @calloc(i64 16384, i64 80)\n\
  %bks = call ptr @calloc(i64 4096, i64 4)\n\
  %bad1 = icmp eq ptr %ents, null\n\
  %bad2 = icmp eq ptr %bks, null\n\
  %bad = or i1 %bad1, %bad2\n\
  br i1 %bad, label %oom, label %fill_bks\n\
oom:\n\
  call void @abort()\n\
  unreachable\n\
fill_bks:\n\
  %i = phi i64 [ 0, %entry ], [ %i1, %fill_step ]\n\
  %more = icmp ult i64 %i, 4096\n\
  br i1 %more, label %fill_step, label %done\n\
fill_step:\n\
  %bp = getelementptr inbounds i32, ptr %bks, i64 %i\n\
  store i32 -1, ptr %bp\n\
  %i1 = add i64 %i, 1\n\
  br label %fill_bks\n\
done:\n\
  store ptr %ents, ptr @__zil_io_entries\n\
  store ptr %bks, ptr @__zil_io_buckets\n\
  ret void\n\
}\n",
    );
}

fn emit_linux_reactor(out: &mut String, linkage: &str) {
    let _ = write!(
        out,
        "\n; Linux x86_64 struct epoll_event (12 bytes packed) represented as [3 x i32]:\n\
;   [0] = events (u32), [1] = data_lo (u32), [2] = data_hi (u32) on little-endian x86_64.\n\
@__zil_io_epfd = internal global i32 -1\n\
@__zil_io_evfd = internal global i32 -1\n\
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
  call void @__zil_io_init_tables()\n\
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
  ; EPOLLIN (1) | EPOLLET (-2147483648) = -2147483647\n\
  store i32 -2147483647, ptr %ev_e\n\
  ; Sentinel data = -1 (0xFFFFFFFF_FFFFFFFF) for eventfd wake\n\
  store i32 -1, ptr %ev_d0\n\
  store i32 -1, ptr %ev_d1\n\
  %rc_ctl = call i32 @epoll_ctl(i32 %ep, i32 1, i32 %ev, ptr %ev_st)\n\
  %spawned = call i1 @__zil_os_spawn_detached(ptr @__zil_io_reactor_thread, ptr null)\n\
  br label %finish_init\n\
finish_init:\n\
  store atomic i32 2, ptr @__zil_io_init_state release, align 4\n\
  ret void\n\
done:\n\
  ret void\n\
}}\n\
define internal ptr @__zil_io_reactor_thread(ptr %arg) {{\n\
entry:\n\
  %ep = load i32, ptr @__zil_io_epfd\n\
  %evfd = load i32, ptr @__zil_io_evfd\n\
  %evs = alloca [128 x [3 x i32]]\n\
  %wakes = alloca [256 x ptr]\n\
  %ev_val = alloca i64\n\
  br label %wait_loop\n\
wait_loop:\n\
  %n = call i32 @epoll_wait(i32 %ep, ptr %evs, i32 128, i32 -1)\n\
  %pos = icmp sgt i32 %n, 0\n\
  br i1 %pos, label %dispatch_begin, label %wait_loop\n\
dispatch_begin:\n\
  %ents = load ptr, ptr @__zil_io_entries\n\
  call void @__zil_os_mu_lock(ptr @__zil_io_mu)\n\
  br label %ev_loop\n\
ev_loop:\n\
  %i = phi i32 [ 0, %dispatch_begin ], [ %i1, %ev_next ]\n\
  %wn = phi i32 [ 0, %dispatch_begin ], [ %wn_next, %ev_next ]\n\
  %more = icmp slt i32 %i, %n\n\
  br i1 %more, label %ev_body, label %dispatch_wake\n\
ev_body:\n\
  %i64 = sext i32 %i to i64\n\
  %mask_p = getelementptr inbounds [128 x [3 x i32]], ptr %evs, i64 0, i64 %i64, i64 0\n\
  %d0_p = getelementptr inbounds [128 x [3 x i32]], ptr %evs, i64 0, i64 %i64, i64 1\n\
  %d1_p = getelementptr inbounds [128 x [3 x i32]], ptr %evs, i64 0, i64 %i64, i64 2\n\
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
  %slot64 = and i64 %data, 65535\n\
  %ev_gen = lshr i64 %data, 16\n\
  %valid_s = icmp ult i64 %slot64, 16384\n\
  br i1 %valid_s, label %chk_gen, label %ev_next\n\
chk_gen:\n\
  %ep_ent = getelementptr inbounds %__zil_io_entry, ptr %ents, i64 %slot64\n\
  %gn_p = getelementptr inbounds %__zil_io_entry, ptr %ep_ent, i32 0, i32 1\n\
  %cur_gen = load i64, ptr %gn_p\n\
  %gen_eq = icmp eq i64 %cur_gen, %ev_gen\n\
  br i1 %gen_eq, label %translate, label %ev_next\n\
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
  ; If same wait_node was armed for both READ and WRITE, clear write side too\n\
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
  %rdl_p = getelementptr inbounds %__zil_wait_node, ptr %rn, i32 0, i32 9\n\
  %r64 = zext i32 %ready to i64\n\
  store i64 %r64, ptr %rdl_p\n\
  %rsl_p = getelementptr inbounds %__zil_wait_node, ptr %rn, i32 0, i32 3\n\
  store atomic i32 0, ptr %rsl_p release, align 4\n\
  %wn64 = sext i32 %wn to i64\n\
  %wslot = getelementptr inbounds [256 x ptr], ptr %wakes, i64 0, i64 %wn64\n\
  store ptr %rw, ptr %wslot\n\
  %wn_r = add i32 %wn, 1\n\
  br label %chk_write\n\
chk_write:\n\
  %wn_mid = phi i32 [ %wn, %translate ], [ %wn, %latch_r ], [ %wn_r, %store_r_res ]\n\
  br i1 %fire_w, label %do_write, label %ev_next\n\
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
  br label %ev_next\n\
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
  %wdl_p = getelementptr inbounds %__zil_wait_node, ptr %wnode, i32 0, i32 9\n\
  %w64 = zext i32 %ready to i64\n\
  store i64 %w64, ptr %wdl_p\n\
  %wsl_p = getelementptr inbounds %__zil_wait_node, ptr %wnode, i32 0, i32 3\n\
  store atomic i32 0, ptr %wsl_p release, align 4\n\
  %wnm64 = sext i32 %wn_mid to i64\n\
  %wslot2 = getelementptr inbounds [256 x ptr], ptr %wakes, i64 0, i64 %wnm64\n\
  store ptr %ww, ptr %wslot2\n\
  %wn_w = add i32 %wn_mid, 1\n\
  br label %ev_next\n\
ev_next:\n\
  %wn_next = phi i32 [ %wn, %drain_evfd ], [ %wn, %decode_slot ], [ %wn, %chk_gen ], [ %wn_mid, %chk_write ], [ %wn_mid, %latch_w ], [ %wn_w, %store_w_res ]\n\
  %i1 = add i32 %i, 1\n\
  br label %ev_loop\n\
dispatch_wake:\n\
  call void @__zil_os_mu_unlock(ptr @__zil_io_mu)\n\
  br label %wake_loop\n\
wake_loop:\n\
  %wi = phi i32 [ 0, %dispatch_wake ], [ %wi1, %wake_step ]\n\
  %wmore = icmp slt i32 %wi, %wn\n\
  br i1 %wmore, label %wake_step, label %wait_loop\n\
wake_step:\n\
  %wi64 = sext i32 %wi to i64\n\
  %wp = getelementptr inbounds [256 x ptr], ptr %wakes, i64 0, i64 %wi64\n\
  %wk = load ptr, ptr %wp\n\
  call void @__zil_async_waker_wake(ptr %wk)\n\
  %wi1 = add i32 %wi, 1\n\
  br label %wake_loop\n\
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
  %bad_fd = icmp slt i64 %fd, 0\n\
  %want = and i32 %events, 3\n\
  %bad_ev = icmp eq i32 %want, 0\n\
  %bad = or i1 %bad_fd, %bad_ev\n\
  br i1 %bad, label %ret_err, label %do_arm\n\
do_arm:\n\
  call void @__zil_io_ensure_init()\n\
  %w = call ptr @__zil_async_cur_waker()\n\
  call void @__zil_os_mu_lock(ptr @__zil_io_mu)\n\
  %ents = load ptr, ptr @__zil_io_entries\n\
  %found = call i32 @__zil_io_find_locked(i64 %fd)\n\
  %is_new = icmp slt i32 %found, 0\n\
  br i1 %is_new, label %alloc_ent, label %have_ent\n\
alloc_ent:\n\
  %new_idx = call i32 @__zil_io_alloc_locked(i64 %fd)\n\
  %alloc_fail = icmp slt i32 %new_idx, 0\n\
  br i1 %alloc_fail, label %unlock_err, label %have_ent\n\
have_ent:\n\
  %idx = phi i32 [ %found, %do_arm ], [ %new_idx, %alloc_ent ]\n\
  %idx64 = sext i32 %idx to i64\n\
  %ep = getelementptr inbounds %__zil_io_entry, ptr %ents, i64 %idx64\n\
  %in_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 8\n\
  %in_v = load i32, ptr %in_p\n\
  %need_add = icmp eq i32 %in_v, 0\n\
  br i1 %need_add, label %add_epoll, label %chk_latched\n\
add_epoll:\n\
  %gn_p0 = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 1\n\
  %gen0 = load i64, ptr %gn_p0\n\
  %gsh = shl i64 %gen0, 16\n\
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
  br i1 %add_ok, label %mark_in, label %add_fail\n\
add_fail:\n\
  %rm_i = call i32 @__zil_io_remove_locked(i64 %fd)\n\
  call void @__zil_io_release_slot_locked(i32 %idx)\n\
  br label %unlock_err\n\
mark_in:\n\
  store i32 1, ptr %in_p\n\
  br label %install_waiter\n\
chk_latched:\n\
  %want_r0 = and i32 %want, 1\n\
  %do_r0 = icmp ne i32 %want_r0, 0\n\
  br i1 %do_r0, label %chk_lr, label %chk_lw\n\
chk_lr:\n\
  %rr_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 6\n\
  %lr = load i32, ptr %rr_p\n\
  %has_lr = icmp ne i32 %lr, 0\n\
  br i1 %has_lr, label %take_lr, label %chk_lw\n\
take_lr:\n\
  store i32 0, ptr %rr_p\n\
  call void @__zil_os_mu_unlock(ptr @__zil_io_mu)\n\
  store i32 %lr, ptr %out_ready\n\
  ret i32 0\n\
chk_lw:\n\
  %want_w0 = and i32 %want, 2\n\
  %do_w0 = icmp ne i32 %want_w0, 0\n\
  br i1 %do_w0, label %chk_lw2, label %install_waiter\n\
chk_lw2:\n\
  %wr_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 7\n\
  %lw = load i32, ptr %wr_p\n\
  %has_lw = icmp ne i32 %lw, 0\n\
  br i1 %has_lw, label %take_lw, label %install_waiter\n\
take_lw:\n\
  store i32 0, ptr %wr_p\n\
  call void @__zil_os_mu_unlock(ptr @__zil_io_mu)\n\
  store i32 %lw, ptr %out_ready\n\
  ret i32 0\n\
install_waiter:\n\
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
  %gn_p1 = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 1\n\
  %gen1 = load i64, ptr %gn_p1\n\
  %dl_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 9\n\
  store i64 %gen1, ptr %dl_p\n\
  %sl_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 3\n\
  %slot1 = add i32 %idx, 1\n\
  store atomic i32 %slot1, ptr %sl_p release, align 4\n\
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
  %bad = icmp slt i64 %fd, 0\n\
  br i1 %bad, label %done, label %do_close\n\
do_close:\n\
  call void @__zil_os_mu_lock(ptr @__zil_io_mu)\n\
  %idx = call i32 @__zil_io_remove_locked(i64 %fd)\n\
  %miss = icmp slt i32 %idx, 0\n\
  br i1 %miss, label %unlock_done, label %found\n\
found:\n\
  %ents = load ptr, ptr @__zil_io_entries\n\
  %idx64 = sext i32 %idx to i64\n\
  %ep = getelementptr inbounds %__zil_io_entry, ptr %ents, i64 %idx64\n\
  %rw_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 2\n\
  %rn_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 3\n\
  %ww_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 4\n\
  %wn_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 5\n\
  %rw = load ptr, ptr %rw_p\n\
  %rn = load ptr, ptr %rn_p\n\
  %ww = load ptr, ptr %ww_p\n\
  %wn = load ptr, ptr %wn_p\n\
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
  call void @__zil_io_release_slot_locked(i32 %idx)\n\
  call void @__zil_os_mu_unlock(ptr @__zil_io_mu)\n\
  %w_r = icmp ne ptr %rw, null\n\
  br i1 %w_r, label %do_wr, label %chk_ww\n\
do_wr:\n\
  call void @__zil_async_waker_wake(ptr %rw)\n\
  br label %chk_ww\n\
chk_ww:\n\
  %w_w = icmp ne ptr %ww, null\n\
  %diff_w = icmp ne ptr %ww, %rw\n\
  %do_ww = and i1 %w_w, %diff_w\n\
  br i1 %do_ww, label %do_wake_w, label %done\n\
do_wake_w:\n\
  call void @__zil_async_waker_wake(ptr %ww)\n\
  ret void\n\
unlock_done:\n\
  call void @__zil_os_mu_unlock(ptr @__zil_io_mu)\n\
  ret void\n\
done:\n\
  ret void\n\
}}\n"
    );
}

fn emit_windows_reactor(out: &mut String, linkage: &str) {
    let _ = write!(
        out,
        "\n; Windows x64 WSAPOLLFD = {{ i64 fd, i16 events, i16 revents }} (16 bytes)\n\
; Non-blocking Winsock2 + WSAPoll reactor with loopback UDP wake socket.\n\
%__zil_wsapollfd = type {{ i64, i16, i16 }}\n\
@__zil_io_wake_sock = internal global i64 -1\n\
@__zil_io_wake_sa = internal global [4 x i32] zeroinitializer\n\
define internal void @__zil_io_wake_reactor() {{\n\
entry:\n\
  %ws = load i64, ptr @__zil_io_wake_sock\n\
  %ok = icmp ne i64 %ws, -1\n\
  br i1 %ok, label %send_one, label %done\n\
send_one:\n\
  %b = alloca i8\n\
  store i8 1, ptr %b\n\
  %rc = call i32 @sendto(i64 %ws, ptr %b, i32 1, i32 0, ptr @__zil_io_wake_sa, i32 16)\n\
  ret void\n\
done:\n\
  ret void\n\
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
  call void @__zil_io_init_tables()\n\
  %wsa = alloca [52 x i64]\n\
  store [52 x i64] zeroinitializer, ptr %wsa\n\
  %wrc = call i32 @WSAStartup(i16 514, ptr %wsa)\n\
  ; AF_INET=2, SOCK_DGRAM=2, IPPROTO_UDP=17\n\
  %ws = call i64 @socket(i32 2, i32 2, i32 17)\n\
  %ws_ok = icmp ne i64 %ws, -1\n\
  br i1 %ws_ok, label %setup_ws, label %finish_init\n\
setup_ws:\n\
  %nb = alloca i32\n\
  store i32 1, ptr %nb\n\
  ; FIONBIO = 0x8004667E (-2147195266)\n\
  %irc = call i32 @ioctlsocket(i64 %ws, i32 -2147195266, ptr %nb)\n\
  ; Bind to 127.0.0.1:0 (AF_INET=2 at word 0, 0x0100007F=16777343 at word 1)\n\
  %sa0 = getelementptr inbounds [4 x i32], ptr @__zil_io_wake_sa, i64 0, i64 0\n\
  %sa1 = getelementptr inbounds [4 x i32], ptr @__zil_io_wake_sa, i64 0, i64 1\n\
  %sa2 = getelementptr inbounds [4 x i32], ptr @__zil_io_wake_sa, i64 0, i64 2\n\
  %sa3 = getelementptr inbounds [4 x i32], ptr @__zil_io_wake_sa, i64 0, i64 3\n\
  store i32 2, ptr %sa0\n\
  store i32 16777343, ptr %sa1\n\
  store i32 0, ptr %sa2\n\
  store i32 0, ptr %sa3\n\
  %brc = call i32 @bind(i64 %ws, ptr @__zil_io_wake_sa, i32 16)\n\
  %salen = alloca i32\n\
  store i32 16, ptr %salen\n\
  %grc = call i32 @getsockname(i64 %ws, ptr @__zil_io_wake_sa, ptr %salen)\n\
  store i64 %ws, ptr @__zil_io_wake_sock\n\
  %sp = call i1 @__zil_os_spawn_detached(ptr @__zil_io_reactor_thread, ptr null)\n\
  br label %finish_init\n\
finish_init:\n\
  store atomic i32 2, ptr @__zil_io_init_state release, align 4\n\
  ret void\n\
done:\n\
  ret void\n\
}}\n\
define internal ptr @__zil_io_reactor_thread(ptr %arg) {{\n\
entry:\n\
  %ws = load i64, ptr @__zil_io_wake_sock\n\
  %pfds = call ptr @calloc(i64 16385, i64 16)\n\
  %idxs = call ptr @calloc(i64 16385, i64 4)\n\
  %gens = call ptr @calloc(i64 16385, i64 8)\n\
  %wakes = call ptr @calloc(i64 32768, i64 8)\n\
  %drain_buf = alloca [64 x i8]\n\
  br label %outer\n\
outer:\n\
  %ents = load ptr, ptr @__zil_io_entries\n\
  call void @__zil_os_mu_lock(ptr @__zil_io_mu)\n\
  %p0_fd = getelementptr inbounds %__zil_wsapollfd, ptr %pfds, i64 0, i32 0\n\
  %p0_ev = getelementptr inbounds %__zil_wsapollfd, ptr %pfds, i64 0, i32 1\n\
  %p0_rv = getelementptr inbounds %__zil_wsapollfd, ptr %pfds, i64 0, i32 2\n\
  store i64 %ws, ptr %p0_fd\n\
  ; POLLRDNORM = 0x0100 (256)\n\
  store i16 256, ptr %p0_ev\n\
  store i16 0, ptr %p0_rv\n\
  %max_i = load i32, ptr @__zil_io_alloc_cur\n\
  br label %scan\n\
scan:\n\
  %si = phi i32 [ 0, %outer ], [ %si1, %scan_next ]\n\
  %cnt = phi i32 [ 1, %outer ], [ %cnt_next, %scan_next ]\n\
  %smore = icmp slt i32 %si, %max_i\n\
  br i1 %smore, label %scan_body, label %do_poll\n\
scan_body:\n\
  %si64 = sext i32 %si to i64\n\
  %ep = getelementptr inbounds %__zil_io_entry, ptr %ents, i64 %si64\n\
  %in_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 8\n\
  %in_v = load i32, ptr %in_p\n\
  %act = icmp ne i32 %in_v, 0\n\
  br i1 %act, label %scan_chk, label %scan_next\n\
scan_chk:\n\
  %rw_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 2\n\
  %ww_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 4\n\
  %rw = load ptr, ptr %rw_p\n\
  %ww = load ptr, ptr %ww_p\n\
  %hr = icmp ne ptr %rw, null\n\
  %hw = icmp ne ptr %ww, null\n\
  %any = or i1 %hr, %hw\n\
  br i1 %any, label %scan_add, label %scan_next\n\
scan_add:\n\
  %fd_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 0\n\
  %gn_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 1\n\
  %efd = load i64, ptr %fd_p\n\
  %egn = load i64, ptr %gn_p\n\
  ; POLLRDNORM = 256, POLLWRNORM = 16\n\
  %er = select i1 %hr, i16 256, i16 0\n\
  %ew = select i1 %hw, i16 16, i16 0\n\
  %ev_m = or i16 %er, %ew\n\
  %c64 = sext i32 %cnt to i64\n\
  %pfd_p = getelementptr inbounds %__zil_wsapollfd, ptr %pfds, i64 %c64, i32 0\n\
  %pev_p = getelementptr inbounds %__zil_wsapollfd, ptr %pfds, i64 %c64, i32 1\n\
  %prv_p = getelementptr inbounds %__zil_wsapollfd, ptr %pfds, i64 %c64, i32 2\n\
  store i64 %efd, ptr %pfd_p\n\
  store i16 %ev_m, ptr %pev_p\n\
  store i16 0, ptr %prv_p\n\
  %ip = getelementptr inbounds i32, ptr %idxs, i64 %c64\n\
  %gp = getelementptr inbounds i64, ptr %gens, i64 %c64\n\
  store i32 %si, ptr %ip\n\
  store i64 %egn, ptr %gp\n\
  %cnt1 = add i32 %cnt, 1\n\
  br label %scan_next\n\
scan_next:\n\
  %cnt_next = phi i32 [ %cnt, %scan_body ], [ %cnt, %scan_chk ], [ %cnt1, %scan_add ]\n\
  %si1 = add i32 %si, 1\n\
  br label %scan\n\
do_poll:\n\
  call void @__zil_os_mu_unlock(ptr @__zil_io_mu)\n\
  %n = call i32 @WSAPoll(ptr %pfds, i32 %cnt, i32 -1)\n\
  %pos = icmp sgt i32 %n, 0\n\
  br i1 %pos, label %chk_wake_sock, label %outer\n\
chk_wake_sock:\n\
  %w_rv = load i16, ptr %p0_rv\n\
  %w_hit = icmp ne i16 %w_rv, 0\n\
  br i1 %w_hit, label %drain_ws, label %disp_start\n\
drain_ws:\n\
  %drc = call i32 @recvfrom(i64 %ws, ptr %drain_buf, i32 64, i32 0, ptr null, ptr null)\n\
  %dmore = icmp sgt i32 %drc, 0\n\
  br i1 %dmore, label %drain_ws, label %disp_start\n\
disp_start:\n\
  call void @__zil_os_mu_lock(ptr @__zil_io_mu)\n\
  br label %dloop\n\
dloop:\n\
  %di = phi i32 [ 1, %disp_start ], [ %di1, %dnext ]\n\
  %wn = phi i32 [ 0, %disp_start ], [ %wn_next, %dnext ]\n\
  %dmore2 = icmp slt i32 %di, %cnt\n\
  br i1 %dmore2, label %dbody, label %dwake_start\n\
dbody:\n\
  %di64 = sext i32 %di to i64\n\
  %drv_p = getelementptr inbounds %__zil_wsapollfd, ptr %pfds, i64 %di64, i32 2\n\
  %drv = load i16, ptr %drv_p\n\
  %hit = icmp ne i16 %drv, 0\n\
  br i1 %hit, label %dhit, label %dnext\n\
dhit:\n\
  %sip = getelementptr inbounds i32, ptr %idxs, i64 %di64\n\
  %sgp = getelementptr inbounds i64, ptr %gens, i64 %di64\n\
  %sidx = load i32, ptr %sip\n\
  %sgen = load i64, ptr %sgp\n\
  %sidx64 = sext i32 %sidx to i64\n\
  %dep = getelementptr inbounds %__zil_io_entry, ptr %ents, i64 %sidx64\n\
  %dgp = getelementptr inbounds %__zil_io_entry, ptr %dep, i32 0, i32 1\n\
  %cgen = load i64, ptr %dgp\n\
  %geq = icmp eq i64 %cgen, %sgen\n\
  br i1 %geq, label %dtrans, label %dnext\n\
dtrans:\n\
  %rv32 = zext i16 %drv to i32\n\
  ; POLLRDNORM=256, POLLWRNORM=16, POLLERR=1, POLLHUP=2, POLLNVAL=4\n\
  %bi = and i32 %rv32, 256\n\
  %hi = icmp ne i32 %bi, 0\n\
  %bo = and i32 %rv32, 16\n\
  %ho = icmp ne i32 %bo, 0\n\
  %be = and i32 %rv32, 1\n\
  %he = icmp ne i32 %be, 0\n\
  %bh = and i32 %rv32, 6\n\
  %hh = icmp ne i32 %bh, 0\n\
  %mi = select i1 %hi, i32 1, i32 0\n\
  %mo = select i1 %ho, i32 2, i32 0\n\
  %me = select i1 %he, i32 4, i32 0\n\
  %mh = select i1 %hh, i32 8, i32 0\n\
  %m0 = or i32 %mi, %mo\n\
  %m1 = or i32 %m0, %me\n\
  %ready = or i32 %m1, %mh\n\
  %eh = or i1 %he, %hh\n\
  %fr = or i1 %hi, %eh\n\
  %fw = or i1 %ho, %eh\n\
  br i1 %fr, label %d_read, label %d_chkw\n\
d_read:\n\
  %drw_p = getelementptr inbounds %__zil_io_entry, ptr %dep, i32 0, i32 2\n\
  %drn_p = getelementptr inbounds %__zil_io_entry, ptr %dep, i32 0, i32 3\n\
  %drw = load ptr, ptr %drw_p\n\
  %drn = load ptr, ptr %drn_p\n\
  %hdrw = icmp ne ptr %drw, null\n\
  br i1 %hdrw, label %dwake_r, label %d_chkw\n\
dwake_r:\n\
  store ptr null, ptr %drw_p\n\
  store ptr null, ptr %drn_p\n\
  %dww0 = getelementptr inbounds %__zil_io_entry, ptr %dep, i32 0, i32 4\n\
  %dwn0 = getelementptr inbounds %__zil_io_entry, ptr %dep, i32 0, i32 5\n\
  %dwnv = load ptr, ptr %dwn0\n\
  %dsame = icmp eq ptr %dwnv, %drn\n\
  br i1 %dsame, label %dclr_w, label %dstore_r\n\
dclr_w:\n\
  store ptr null, ptr %dww0\n\
  store ptr null, ptr %dwn0\n\
  br label %dstore_r\n\
dstore_r:\n\
  %rdl = getelementptr inbounds %__zil_wait_node, ptr %drn, i32 0, i32 9\n\
  %r64 = zext i32 %ready to i64\n\
  store i64 %r64, ptr %rdl\n\
  %rsl = getelementptr inbounds %__zil_wait_node, ptr %drn, i32 0, i32 3\n\
  store atomic i32 0, ptr %rsl release, align 4\n\
  %wn64 = sext i32 %wn to i64\n\
  %ws_p = getelementptr inbounds ptr, ptr %wakes, i64 %wn64\n\
  store ptr %drw, ptr %ws_p\n\
  %wn_r = add i32 %wn, 1\n\
  br label %d_chkw\n\
d_chkw:\n\
  %wn_mid = phi i32 [ %wn, %dtrans ], [ %wn, %d_read ], [ %wn_r, %dstore_r ]\n\
  br i1 %fw, label %d_write, label %dnext\n\
d_write:\n\
  %dww_p = getelementptr inbounds %__zil_io_entry, ptr %dep, i32 0, i32 4\n\
  %dwn_p = getelementptr inbounds %__zil_io_entry, ptr %dep, i32 0, i32 5\n\
  %dww = load ptr, ptr %dww_p\n\
  %dwn = load ptr, ptr %dwn_p\n\
  %hdww = icmp ne ptr %dww, null\n\
  br i1 %hdww, label %dwake_w, label %dnext\n\
dwake_w:\n\
  store ptr null, ptr %dww_p\n\
  store ptr null, ptr %dwn_p\n\
  %drw1 = getelementptr inbounds %__zil_io_entry, ptr %dep, i32 0, i32 2\n\
  %drn1 = getelementptr inbounds %__zil_io_entry, ptr %dep, i32 0, i32 3\n\
  %drnv = load ptr, ptr %drn1\n\
  %dsame1 = icmp eq ptr %drnv, %dwn\n\
  br i1 %dsame1, label %dclr_r, label %dstore_w\n\
dclr_r:\n\
  store ptr null, ptr %drw1\n\
  store ptr null, ptr %drn1\n\
  br label %dstore_w\n\
dstore_w:\n\
  %wdl = getelementptr inbounds %__zil_wait_node, ptr %dwn, i32 0, i32 9\n\
  %w64 = zext i32 %ready to i64\n\
  store i64 %w64, ptr %wdl\n\
  %wsl = getelementptr inbounds %__zil_wait_node, ptr %dwn, i32 0, i32 3\n\
  store atomic i32 0, ptr %wsl release, align 4\n\
  %wnm64 = sext i32 %wn_mid to i64\n\
  %ws_p2 = getelementptr inbounds ptr, ptr %wakes, i64 %wnm64\n\
  store ptr %dww, ptr %ws_p2\n\
  %wn_w = add i32 %wn_mid, 1\n\
  br label %dnext\n\
dnext:\n\
  %wn_next = phi i32 [ %wn, %dbody ], [ %wn, %dhit ], [ %wn_mid, %d_chkw ], [ %wn_mid, %d_write ], [ %wn_w, %dstore_w ]\n\
  %di1 = add i32 %di, 1\n\
  br label %dloop\n\
dwake_start:\n\
  call void @__zil_os_mu_unlock(ptr @__zil_io_mu)\n\
  br label %dwloop\n\
dwloop:\n\
  %wi = phi i32 [ 0, %dwake_start ], [ %wi1, %dwstep ]\n\
  %wmore = icmp slt i32 %wi, %wn\n\
  br i1 %wmore, label %dwstep, label %outer\n\
dwstep:\n\
  %wi64 = sext i32 %wi to i64\n\
  %wp = getelementptr inbounds ptr, ptr %wakes, i64 %wi64\n\
  %wk = load ptr, ptr %wp\n\
  call void @__zil_async_waker_wake(ptr %wk)\n\
  %wi1 = add i32 %wi, 1\n\
  br label %dwloop\n\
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
  %bad_fd = icmp eq i64 %fd, -1\n\
  %want = and i32 %events, 3\n\
  %bad_ev = icmp eq i32 %want, 0\n\
  %bad = or i1 %bad_fd, %bad_ev\n\
  br i1 %bad, label %ret_err, label %do_arm\n\
do_arm:\n\
  call void @__zil_io_ensure_init()\n\
  %w = call ptr @__zil_async_cur_waker()\n\
  call void @__zil_os_mu_lock(ptr @__zil_io_mu)\n\
  %ents = load ptr, ptr @__zil_io_entries\n\
  %found = call i32 @__zil_io_find_locked(i64 %fd)\n\
  %is_new = icmp slt i32 %found, 0\n\
  br i1 %is_new, label %alloc_ent, label %have_ent\n\
alloc_ent:\n\
  %new_idx = call i32 @__zil_io_alloc_locked(i64 %fd)\n\
  %alloc_fail = icmp slt i32 %new_idx, 0\n\
  br i1 %alloc_fail, label %unlock_err, label %have_ent\n\
have_ent:\n\
  %idx = phi i32 [ %found, %do_arm ], [ %new_idx, %alloc_ent ]\n\
  %idx64 = sext i32 %idx to i64\n\
  %ep = getelementptr inbounds %__zil_io_entry, ptr %ents, i64 %idx64\n\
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
  %gn_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 1\n\
  %gen = load i64, ptr %gn_p\n\
  %dl_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 9\n\
  store i64 %gen, ptr %dl_p\n\
  %sl_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 3\n\
  %slot1 = add i32 %idx, 1\n\
  store atomic i32 %slot1, ptr %sl_p release, align 4\n\
  call void @__zil_os_mu_unlock(ptr @__zil_io_mu)\n\
  call void @__zil_io_wake_reactor()\n\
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
  %bad = icmp eq i64 %fd, -1\n\
  br i1 %bad, label %done, label %do_close\n\
do_close:\n\
  call void @__zil_os_mu_lock(ptr @__zil_io_mu)\n\
  %idx = call i32 @__zil_io_remove_locked(i64 %fd)\n\
  %miss = icmp slt i32 %idx, 0\n\
  br i1 %miss, label %unlock_done, label %found\n\
found:\n\
  %ents = load ptr, ptr @__zil_io_entries\n\
  %idx64 = sext i32 %idx to i64\n\
  %ep = getelementptr inbounds %__zil_io_entry, ptr %ents, i64 %idx64\n\
  %rw_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 2\n\
  %rn_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 3\n\
  %ww_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 4\n\
  %wn_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 5\n\
  %rw = load ptr, ptr %rw_p\n\
  %rn = load ptr, ptr %rn_p\n\
  %ww = load ptr, ptr %ww_p\n\
  %wn = load ptr, ptr %wn_p\n\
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
  br i1 %do_wn, label %mark_wn, label %rel_slot\n\
mark_wn:\n\
  %wdl = getelementptr inbounds %__zil_wait_node, ptr %wn, i32 0, i32 9\n\
  store i64 8, ptr %wdl\n\
  %wsl = getelementptr inbounds %__zil_wait_node, ptr %wn, i32 0, i32 3\n\
  store atomic i32 0, ptr %wsl release, align 4\n\
  br label %rel_slot\n\
rel_slot:\n\
  call void @__zil_io_release_slot_locked(i32 %idx)\n\
  call void @__zil_os_mu_unlock(ptr @__zil_io_mu)\n\
  call void @__zil_io_wake_reactor()\n\
  %w_r = icmp ne ptr %rw, null\n\
  br i1 %w_r, label %do_wr, label %chk_ww\n\
do_wr:\n\
  call void @__zil_async_waker_wake(ptr %rw)\n\
  br label %chk_ww\n\
chk_ww:\n\
  %w_w = icmp ne ptr %ww, null\n\
  %diff_w = icmp ne ptr %ww, %rw\n\
  %do_ww = and i1 %w_w, %diff_w\n\
  br i1 %do_ww, label %do_wake_w, label %done\n\
do_wake_w:\n\
  call void @__zil_async_waker_wake(ptr %ww)\n\
  ret void\n\
unlock_done:\n\
  call void @__zil_os_mu_unlock(ptr @__zil_io_mu)\n\
  ret void\n\
done:\n\
  ret void\n\
}}\n"
    );
}

fn emit_shared_poll_and_disarm(out: &mut String, linkage: &str) {
    let _ = write!(
        out,
        "\ndefine {linkage}i32 @__zil_async_io_poll(ptr %node, ptr %cancel_ptr, ptr %out_ready) {{\n\
entry:\n\
  %has_c = icmp ne ptr %cancel_ptr, null\n\
  br i1 %has_c, label %chk_c, label %chk_slot\n\
chk_c:\n\
  %cv = load atomic i32, ptr %cancel_ptr acquire, align 4\n\
  %is_c = icmp ne i32 %cv, 0\n\
  br i1 %is_c, label %do_canc, label %chk_slot\n\
do_canc:\n\
  call void @__zil_async_io_disarm(ptr %node)\n\
  ret i32 2\n\
chk_slot:\n\
  %sl_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 3\n\
  %sl = load atomic i32, ptr %sl_p acquire, align 4\n\
  %done = icmp eq i32 %sl, 0\n\
  br i1 %done, label %ready, label %pending\n\
ready:\n\
  %dl_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 9\n\
  %res64 = load i64, ptr %dl_p\n\
  %res32 = trunc i64 %res64 to i32\n\
  store i32 %res32, ptr %out_ready\n\
  ret i32 0\n\
pending:\n\
  ret i32 1\n\
}}\n\
define {linkage}void @__zil_async_io_disarm(ptr %node) {{\n\
entry:\n\
  %is_null = icmp eq ptr %node, null\n\
  br i1 %is_null, label %done, label %fast_chk\n\
fast_chk:\n\
  %sl_p = getelementptr inbounds %__zil_wait_node, ptr %node, i32 0, i32 3\n\
  %sl_fast = load atomic i32, ptr %sl_p acquire, align 4\n\
  %armed = icmp sgt i32 %sl_fast, 0\n\
  br i1 %armed, label %slow_path, label %done\n\
slow_path:\n\
  %s = load atomic i32, ptr @__zil_io_init_state acquire, align 4\n\
  %ready = icmp eq i32 %s, 2\n\
  br i1 %ready, label %lock_disarm, label %done\n\
lock_disarm:\n\
  call void @__zil_os_mu_lock(ptr @__zil_io_mu)\n\
  %sl = load atomic i32, ptr %sl_p acquire, align 4\n\
  %still = icmp sgt i32 %sl, 0\n\
  br i1 %still, label %do_detach, label %unlock\n\
do_detach:\n\
  %idx = sub i32 %sl, 1\n\
  %idx64 = sext i32 %idx to i64\n\
  %ents = load ptr, ptr @__zil_io_entries\n\
  %ep = getelementptr inbounds %__zil_io_entry, ptr %ents, i64 %idx64\n\
  %rw_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 2\n\
  %rn_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 3\n\
  %rn = load ptr, ptr %rn_p\n\
  %match_r = icmp eq ptr %rn, %node\n\
  br i1 %match_r, label %clr_r, label %chk_w\n\
clr_r:\n\
  store ptr null, ptr %rw_p\n\
  store ptr null, ptr %rn_p\n\
  br label %chk_w\n\
chk_w:\n\
  %ww_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 4\n\
  %wn_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 5\n\
  %wn = load ptr, ptr %wn_p\n\
  %match_w = icmp eq ptr %wn, %node\n\
  br i1 %match_w, label %clr_w, label %clr_slot\n\
clr_w:\n\
  store ptr null, ptr %ww_p\n\
  store ptr null, ptr %wn_p\n\
  br label %clr_slot\n\
clr_slot:\n\
  store atomic i32 0, ptr %sl_p release, align 4\n\
  br label %unlock\n\
unlock:\n\
  call void @__zil_os_mu_unlock(ptr @__zil_io_mu)\n\
  ret void\n\
done:\n\
  ret void\n\
}}\n"
    );
}
