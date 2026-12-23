//! Windows x64 non-blocking Winsock2 + `WSAPoll` event-driven I/O reactor
//! with loopback UDP wake socket, dynamic 1M chunked slot table, 16,384-bucket
//! socket hash table, and dynamically growing poll arrays.

use std::fmt::Write as _;

pub(super) fn emit_windows_reactor(out: &mut String, linkage: &str) {
    let _ = write!(
        out,
        "\n; Windows x64 WSAPOLLFD = {{ i64 fd, i16 events, i16 revents }} (16 bytes)\n\
%__zil_wsapollfd = type {{ i64, i16, i16 }}\n\
@__zil_io_buckets = internal global ptr null\n\
@__zil_io_wake_sock = internal global i64 -1\n\
@__zil_io_wake_sa = internal global [4 x i32] zeroinitializer\n\
define internal i32 @__zil_io_win_bucket_idx(i64 %fd) {{\n\
entry:\n\
  %s1 = lshr i64 %fd, 4\n\
  %s2 = lshr i64 %fd, 12\n\
  %x1 = xor i64 %fd, %s1\n\
  %x2 = xor i64 %x1, %s2\n\
  %m = and i64 %x2, 16383\n\
  %idx = trunc i64 %m to i32\n\
  ret i32 %idx\n\
}}\n\
define internal i32 @__zil_io_win_find_locked(i64 %fd) {{\n\
entry:\n\
  %bks = load ptr, ptr @__zil_io_buckets\n\
  %bi = call i32 @__zil_io_win_bucket_idx(i64 %fd)\n\
  %bi64 = zext i32 %bi to i64\n\
  %bp = getelementptr inbounds i32, ptr %bks, i64 %bi64\n\
  %head = load i32, ptr %bp\n\
  br label %loop\n\
loop:\n\
  %cur = phi i32 [ %head, %entry ], [ %nxt, %step ]\n\
  %end = icmp slt i32 %cur, 0\n\
  br i1 %end, label %not_found, label %chk\n\
chk:\n\
  %ep = call ptr @__zil_io_slot_ptr_atomic(i32 %cur)\n\
  %fp = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 0\n\
  %efd = load i64, ptr %fp\n\
  %hit = icmp eq i64 %efd, %fd\n\
  br i1 %hit, label %found, label %step\n\
step:\n\
  %np = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 10\n\
  %nxt = load i32, ptr %np\n\
  br label %loop\n\
found:\n\
  ret i32 %cur\n\
not_found:\n\
  ret i32 -1\n\
}}\n\
define internal void @__zil_io_win_link_locked(i64 %fd, i32 %idx) {{\n\
entry:\n\
  %bks = load ptr, ptr @__zil_io_buckets\n\
  %bi = call i32 @__zil_io_win_bucket_idx(i64 %fd)\n\
  %bi64 = zext i32 %bi to i64\n\
  %bp = getelementptr inbounds i32, ptr %bks, i64 %bi64\n\
  %old_hd = load i32, ptr %bp\n\
  %ep = call ptr @__zil_io_slot_ptr_atomic(i32 %idx)\n\
  %nb_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 10\n\
  store i32 %old_hd, ptr %nb_p\n\
  store i32 %idx, ptr %bp\n\
  ret void\n\
}}\n\
define internal i32 @__zil_io_win_remove_locked(i64 %fd) {{\n\
entry:\n\
  %bks = load ptr, ptr @__zil_io_buckets\n\
  %bi = call i32 @__zil_io_win_bucket_idx(i64 %fd)\n\
  %bi64 = zext i32 %bi to i64\n\
  %bp = getelementptr inbounds i32, ptr %bks, i64 %bi64\n\
  %head = load i32, ptr %bp\n\
  br label %loop\n\
loop:\n\
  %cur = phi i32 [ %head, %entry ], [ %nxt, %step ]\n\
  %prev = phi i32 [ -1, %entry ], [ %cur, %step ]\n\
  %end = icmp slt i32 %cur, 0\n\
  br i1 %end, label %not_found, label %chk\n\
chk:\n\
  %ep = call ptr @__zil_io_slot_ptr_atomic(i32 %cur)\n\
  %fp = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 0\n\
  %efd = load i64, ptr %fp\n\
  %hit = icmp eq i64 %efd, %fd\n\
  br i1 %hit, label %unlink, label %step\n\
step:\n\
  %np = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 10\n\
  %nxt = load i32, ptr %np\n\
  br label %loop\n\
unlink:\n\
  %unp = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 10\n\
  %unxt = load i32, ptr %unp\n\
  %is_hd = icmp slt i32 %prev, 0\n\
  br i1 %is_hd, label %fix_hd, label %fix_prev\n\
fix_hd:\n\
  store i32 %unxt, ptr %bp\n\
  br label %ret_hit\n\
fix_prev:\n\
  %pep = call ptr @__zil_io_slot_ptr_atomic(i32 %prev)\n\
  %pnp = getelementptr inbounds %__zil_io_entry, ptr %pep, i32 0, i32 10\n\
  store i32 %unxt, ptr %pnp\n\
  br label %ret_hit\n\
ret_hit:\n\
  store i32 -1, ptr %unp\n\
  ret i32 %cur\n\
not_found:\n\
  ret i32 -1\n\
}}\n\
define internal void @__zil_io_win_init_buckets() {{\n\
entry:\n\
  %bks = call ptr @calloc(i64 16384, i64 4)\n\
  %bad = icmp eq ptr %bks, null\n\
  br i1 %bad, label %oom, label %fill\n\
oom:\n\
  call void @abort()\n\
  unreachable\n\
fill:\n\
  %i = phi i64 [ 0, %entry ], [ %i1, %step ]\n\
  %more = icmp ult i64 %i, 16384\n\
  br i1 %more, label %step, label %done\n\
step:\n\
  %bp = getelementptr inbounds i32, ptr %bks, i64 %i\n\
  store i32 -1, ptr %bp\n\
  %i1 = add i64 %i, 1\n\
  br label %fill\n\
done:\n\
  store ptr %bks, ptr @__zil_io_buckets\n\
  ret void\n\
}}\n\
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
  call void @__zil_os_mu_init(ptr @__zil_io_mu)\n\
  call void @__zil_io_win_init_buckets()\n\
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
  %cap_p = alloca i32\n\
  %pfds_p = alloca ptr\n\
  %idxs_p = alloca ptr\n\
  %gens_p = alloca ptr\n\
  %wakes_p = alloca ptr\n\
  store i32 1024, ptr %cap_p\n\
  %pfds0 = call ptr @calloc(i64 1024, i64 16)\n\
  %idxs0 = call ptr @calloc(i64 1024, i64 4)\n\
  %gens0 = call ptr @calloc(i64 1024, i64 8)\n\
  %wakes0 = call ptr @calloc(i64 2048, i64 8)\n\
  store ptr %pfds0, ptr %pfds_p\n\
  store ptr %idxs0, ptr %idxs_p\n\
  store ptr %gens0, ptr %gens_p\n\
  store ptr %wakes0, ptr %wakes_p\n\
  %drain_buf = alloca [64 x i8]\n\
  br label %outer\n\
outer:\n\
  call void @__zil_os_mu_lock(ptr @__zil_io_mu)\n\
  %max_i = load i32, ptr @__zil_io_alloc_cur\n\
  %need = add i32 %max_i, 1\n\
  %cur_cap = load i32, ptr %cap_p\n\
  %need_grow = icmp sgt i32 %need, %cur_cap\n\
  br i1 %need_grow, label %grow_calc, label %build_pfds\n\
grow_calc:\n\
  %gc = phi i32 [ %cur_cap, %outer ], [ %gc2, %grow_calc ]\n\
  %gc2 = shl i32 %gc, 1\n\
  %still_sm = icmp slt i32 %gc2, %need\n\
  br i1 %still_sm, label %grow_calc, label %do_grow\n\
do_grow:\n\
  %gc64 = sext i32 %gc2 to i64\n\
  %op = load ptr, ptr %pfds_p\n\
  %oi = load ptr, ptr %idxs_p\n\
  %og = load ptr, ptr %gens_p\n\
  %ow = load ptr, ptr %wakes_p\n\
  %sz_p = mul i64 %gc64, 16\n\
  %sz_i = mul i64 %gc64, 4\n\
  %sz_g = mul i64 %gc64, 8\n\
  %sz_w = mul i64 %gc64, 16\n\
  %np = call ptr @realloc(ptr %op, i64 %sz_p)\n\
  %ni = call ptr @realloc(ptr %oi, i64 %sz_i)\n\
  %ng = call ptr @realloc(ptr %og, i64 %sz_g)\n\
  %nw = call ptr @realloc(ptr %ow, i64 %sz_w)\n\
  %b1 = icmp eq ptr %np, null\n\
  %b2 = icmp eq ptr %ni, null\n\
  %b3 = icmp eq ptr %ng, null\n\
  %b4 = icmp eq ptr %nw, null\n\
  %b12 = or i1 %b1, %b2\n\
  %b34 = or i1 %b3, %b4\n\
  %bad_g = or i1 %b12, %b34\n\
  br i1 %bad_g, label %grow_oom, label %grow_ok\n\
grow_oom:\n\
  call void @abort()\n\
  unreachable\n\
grow_ok:\n\
  store ptr %np, ptr %pfds_p\n\
  store ptr %ni, ptr %idxs_p\n\
  store ptr %ng, ptr %gens_p\n\
  store ptr %nw, ptr %wakes_p\n\
  store i32 %gc2, ptr %cap_p\n\
  br label %build_pfds\n\
build_pfds:\n\
  %pfds = load ptr, ptr %pfds_p\n\
  %idxs = load ptr, ptr %idxs_p\n\
  %gens = load ptr, ptr %gens_p\n\
  %wakes = load ptr, ptr %wakes_p\n\
  %p0_fd = getelementptr inbounds %__zil_wsapollfd, ptr %pfds, i64 0, i32 0\n\
  %p0_ev = getelementptr inbounds %__zil_wsapollfd, ptr %pfds, i64 0, i32 1\n\
  %p0_rv = getelementptr inbounds %__zil_wsapollfd, ptr %pfds, i64 0, i32 2\n\
  store i64 %ws, ptr %p0_fd\n\
  ; POLLRDNORM = 0x0100 (256)\n\
  store i16 256, ptr %p0_ev\n\
  store i16 0, ptr %p0_rv\n\
  br label %scan\n\
scan:\n\
  %si = phi i32 [ 0, %build_pfds ], [ %si1, %scan_next ]\n\
  %cnt = phi i32 [ 1, %build_pfds ], [ %cnt_next, %scan_next ]\n\
  %smore = icmp slt i32 %si, %max_i\n\
  br i1 %smore, label %scan_body, label %do_poll\n\
scan_body:\n\
  %ep = call ptr @__zil_io_slot_ptr_atomic(i32 %si)\n\
  %ep_ok = icmp ne ptr %ep, null\n\
  br i1 %ep_ok, label %scan_lock, label %scan_next\n\
scan_lock:\n\
  call void @__zil_io_ent_lock(ptr %ep)\n\
  %in_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 8\n\
  %in_v = load i32, ptr %in_p\n\
  %act = icmp ne i32 %in_v, 0\n\
  br i1 %act, label %scan_chk, label %scan_unlock_skip\n\
scan_chk:\n\
  %rw_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 2\n\
  %ww_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 4\n\
  %rw = load ptr, ptr %rw_p\n\
  %ww = load ptr, ptr %ww_p\n\
  %hr = icmp ne ptr %rw, null\n\
  %hw = icmp ne ptr %ww, null\n\
  %any = or i1 %hr, %hw\n\
  br i1 %any, label %scan_add, label %scan_unlock_skip\n\
scan_add:\n\
  %fd_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 0\n\
  %gn_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 1\n\
  %efd = load i64, ptr %fd_p\n\
  %egn = load i64, ptr %gn_p\n\
  call void @__zil_io_ent_unlock(ptr %ep)\n\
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
scan_unlock_skip:\n\
  call void @__zil_io_ent_unlock(ptr %ep)\n\
  br label %scan_next\n\
scan_next:\n\
  %cnt_next = phi i32 [ %cnt, %scan_body ], [ %cnt, %scan_unlock_skip ], [ %cnt1, %scan_add ]\n\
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
  br i1 %w_hit, label %drain_ws, label %dloop\n\
drain_ws:\n\
  %drc = call i32 @recvfrom(i64 %ws, ptr %drain_buf, i32 64, i32 0, ptr null, ptr null)\n\
  %dmore = icmp sgt i32 %drc, 0\n\
  br i1 %dmore, label %drain_ws, label %dloop\n\
dloop:\n\
  %di = phi i32 [ 1, %chk_wake_sock ], [ 1, %drain_ws ], [ %di1, %dnext ]\n\
  %wn = phi i32 [ 0, %chk_wake_sock ], [ 0, %drain_ws ], [ %wn_next, %dnext ]\n\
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
  %dep = call ptr @__zil_io_slot_ptr_atomic(i32 %sidx)\n\
  %dep_ok = icmp ne ptr %dep, null\n\
  br i1 %dep_ok, label %dlock, label %dnext\n\
dlock:\n\
  call void @__zil_io_ent_lock(ptr %dep)\n\
  %dgp = getelementptr inbounds %__zil_io_entry, ptr %dep, i32 0, i32 1\n\
  %cgen = load i64, ptr %dgp\n\
  %geq = icmp eq i64 %cgen, %sgen\n\
  br i1 %geq, label %dtrans, label %dunlock_skip\n\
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
  call void @__zil_async_waker_pin(ptr %drw)\n\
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
  br i1 %fw, label %d_write, label %dunlock_done\n\
d_write:\n\
  %dww_p = getelementptr inbounds %__zil_io_entry, ptr %dep, i32 0, i32 4\n\
  %dwn_p = getelementptr inbounds %__zil_io_entry, ptr %dep, i32 0, i32 5\n\
  %dww = load ptr, ptr %dww_p\n\
  %dwn = load ptr, ptr %dwn_p\n\
  %hdww = icmp ne ptr %dww, null\n\
  br i1 %hdww, label %dwake_w, label %dunlock_done\n\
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
  call void @__zil_async_waker_pin(ptr %dww)\n\
  %wdl = getelementptr inbounds %__zil_wait_node, ptr %dwn, i32 0, i32 9\n\
  %w64 = zext i32 %ready to i64\n\
  store i64 %w64, ptr %wdl\n\
  %wsl = getelementptr inbounds %__zil_wait_node, ptr %dwn, i32 0, i32 3\n\
  store atomic i32 0, ptr %wsl release, align 4\n\
  %wnm64 = sext i32 %wn_mid to i64\n\
  %ws_p2 = getelementptr inbounds ptr, ptr %wakes, i64 %wnm64\n\
  store ptr %dww, ptr %ws_p2\n\
  %wn_w = add i32 %wn_mid, 1\n\
  br label %dunlock_done\n\
dunlock_skip:\n\
  call void @__zil_io_ent_unlock(ptr %dep)\n\
  br label %dnext\n\
dunlock_done:\n\
  %wn_ent = phi i32 [ %wn_mid, %d_chkw ], [ %wn_mid, %d_write ], [ %wn_w, %dstore_w ]\n\
  call void @__zil_io_ent_unlock(ptr %dep)\n\
  br label %dnext\n\
dnext:\n\
  %wn_next = phi i32 [ %wn, %dbody ], [ %wn, %dhit ], [ %wn, %dunlock_skip ], [ %wn_ent, %dunlock_done ]\n\
  %di1 = add i32 %di, 1\n\
  br label %dloop\n\
dwake_start:\n\
  %has_w = icmp sgt i32 %wn, 0\n\
  br i1 %has_w, label %do_batch_wake, label %outer\n\
do_batch_wake:\n\
  call void @__zil_async_waker_wake_batch(ptr %wakes, i32 %wn)\n\
  br label %outer\n\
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
  %found = call i32 @__zil_io_win_find_locked(i64 %fd)\n\
  %is_new = icmp slt i32 %found, 0\n\
  br i1 %is_new, label %alloc_ent, label %have_ent\n\
alloc_ent:\n\
  %new_idx = call i32 @__zil_io_alloc_slot_locked(i64 %fd)\n\
  %alloc_fail = icmp slt i32 %new_idx, 0\n\
  br i1 %alloc_fail, label %unlock_err, label %link_new\n\
link_new:\n\
  call void @__zil_io_win_link_locked(i64 %fd, i32 %new_idx)\n\
  br label %have_ent\n\
have_ent:\n\
  %idx = phi i32 [ %found, %do_arm ], [ %new_idx, %link_new ]\n\
  %ep = call ptr @__zil_io_slot_ptr_atomic(i32 %idx)\n\
  call void @__zil_io_ent_lock(ptr %ep)\n\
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
  call void @__zil_io_ent_unlock(ptr %ep)\n\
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
  %idx = call i32 @__zil_io_win_remove_locked(i64 %fd)\n\
  %miss = icmp slt i32 %idx, 0\n\
  br i1 %miss, label %unlock_done, label %found\n\
found:\n\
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
  br i1 %do_wn, label %mark_wn, label %rel_slot\n\
mark_wn:\n\
  %wdl = getelementptr inbounds %__zil_wait_node, ptr %wn, i32 0, i32 9\n\
  store i64 8, ptr %wdl\n\
  %wsl = getelementptr inbounds %__zil_wait_node, ptr %wn, i32 0, i32 3\n\
  store atomic i32 0, ptr %wsl release, align 4\n\
  br label %rel_slot\n\
rel_slot:\n\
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
  call void @__zil_io_wake_reactor()\n\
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
