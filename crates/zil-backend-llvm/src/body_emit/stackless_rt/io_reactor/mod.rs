//! Event-driven non-blocking async I/O reactor (`__zil_async_io_arm`,
//! `__zil_async_io_poll`, `__zil_async_io_disarm`, `__zil_async_io_close`).
//!
//! Emitted ONLY when `CodegenReachability::uses_async_io` is true so non-I/O,
//! bare-metal, and no-heap builds incur zero code-size or runtime overhead
//! (`spec/async.md §10.2–§10.4`).
//!
//! Architecture:
//! - **Dynamic 2-level chunked slot table** (`1024` chunks × `1024` entries =
//!   up to **1,048,576** concurrent descriptors, allocated lazily in 128 KiB
//!   chunks on demand with zero pointer invalidation).
//! - **Per-entry cache-line-isolated TTAS spinlock** (`%__zil_io_entry` padded
//!   to 128 bytes with all hot fields in the first 64-byte cache line), keeping
//!   `@__zil_io_mu` completely off the Linux steady-state `epoll_wait`, `arm`,
//!   and `disarm` hot paths.
//! - **Strict 2-level lock order**: `@__zil_io_mu` → `ep->entry_lock` (never
//!   reversed; waker wakes always run outside all I/O locks).
//! - **Platform backends**:
//!   - `linux`: lock-free 2-level direct `fd -> slot` lookup, persistent
//!     `EPOLLET`, 1,024-event `epoll_wait` batches, 20-bit slot / 44-bit epoch
//!     packing, and single-call batch FIFO waker dispatch.
//!   - `windows`: non-blocking Winsock2 `WSAPoll` with loopback UDP wake socket,
//!     16,384-bucket socket hash table, and dynamically growing poll arrays.
//!
//! Layout of `%__zil_io_entry` (128 bytes; hot fields in first 64-byte line):
//!   0: i64 fd            (-1 when free)
//!   1: i64 gen           (monotonic 44-bit generation / epoch)
//!   2: ptr read_waker    (%__zil_waker*)
//!   3: ptr read_node     (%__zil_wait_node*)
//!   4: ptr write_waker   (%__zil_waker*)
//!   5: ptr write_node    (%__zil_wait_node*)
//!   6: i32 read_ready    (latched ready bits: 1=READ, 4=ERR, 8=HUP)
//!   7: i32 write_ready   (latched ready bits: 2=WRITE, 4=ERR, 8=HUP)
//!   8: i32 in_reactor    (0=not registered, 1=active in epoll/WSAPoll)
//!   9: i32 entry_lock    (per-entry TTAS atomic spinlock: 0=free, 1=held)
//!  10: i32 next_bucket   (Windows socket hash-chain next index, -1=end)
//!  11: i32 next_free     (free-list next index, -1=end)
//!  12: [7 x i64] _pad    (pads struct to 128 bytes for zero false sharing)

mod linux;
mod windows;

use std::fmt::Write as _;

pub(super) fn emit_decls(out: &mut String) {
    out.push_str("declare i32 @__zil_async_io_arm(ptr, i64, i32, ptr, ptr)\n");
    out.push_str("declare i32 @__zil_async_io_poll(ptr, ptr, ptr)\n");
    out.push_str("declare void @__zil_async_io_disarm(ptr)\n");
    out.push_str("declare void @__zil_async_io_close(i64)\n");
}

pub(super) fn emit_defs(out: &mut String, linkage: &str, is_windows: bool) {
    emit_shared_types_and_chunks(out);
    if is_windows {
        windows::emit_windows_reactor(out, linkage);
    } else {
        linux::emit_linux_reactor(out, linkage);
    }
    emit_shared_poll_and_disarm(out, linkage);
}

fn emit_shared_types_and_chunks(out: &mut String) {
    out.push_str(
        "\n%__zil_io_entry = type { i64, i64, ptr, ptr, ptr, ptr, i32, i32, i32, i32, i32, i32, [7 x i64] }\n\
@__zil_io_init_state = internal global i32 0\n\
@__zil_io_mu = internal global [8 x i64] zeroinitializer\n\
@__zil_io_chunks = internal global [1024 x i64] zeroinitializer\n\
@__zil_io_alloc_cur = internal global i32 0\n\
@__zil_io_free_head = internal global i32 -1\n\
define internal void @__zil_io_ent_lock(ptr %ep) {\n\
entry:\n\
  %lp = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 9\n\
  br label %try_lock\n\
try_lock:\n\
  %cas = cmpxchg ptr %lp, i32 0, i32 1 acquire monotonic\n\
  %won = extractvalue { i32, i1 } %cas, 1\n\
  br i1 %won, label %done, label %spin\n\
spin:\n\
  call void @llvm.x86.sse2.pause()\n\
  %v = load atomic i32, ptr %lp monotonic, align 4\n\
  %free = icmp eq i32 %v, 0\n\
  br i1 %free, label %try_lock, label %spin\n\
done:\n\
  ret void\n\
}\n\
define internal void @__zil_io_ent_unlock(ptr %ep) {\n\
entry:\n\
  %lp = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 9\n\
  store atomic i32 0, ptr %lp release, align 4\n\
  ret void\n\
}\n\
define internal ptr @__zil_io_slot_ptr_atomic(i32 %idx) {\n\
entry:\n\
  %ok = icmp ult i32 %idx, 1048576\n\
  br i1 %ok, label %lookup, label %ret_null\n\
lookup:\n\
  %ci = lshr i32 %idx, 10\n\
  %off = and i32 %idx, 1023\n\
  %ci64 = zext i32 %ci to i64\n\
  %cp = getelementptr inbounds [1024 x i64], ptr @__zil_io_chunks, i64 0, i64 %ci64\n\
  %ch_i = load atomic i64, ptr %cp acquire, align 8\n\
  %has = icmp ne i64 %ch_i, 0\n\
  br i1 %has, label %got, label %ret_null\n\
got:\n\
  %ch = inttoptr i64 %ch_i to ptr\n\
  %off64 = zext i32 %off to i64\n\
  %ep = getelementptr inbounds %__zil_io_entry, ptr %ch, i64 %off64\n\
  ret ptr %ep\n\
ret_null:\n\
  ret ptr null\n\
}\n\
define internal i32 @__zil_io_alloc_slot_locked(i64 %fd) {\n\
entry:\n\
  %fh = load i32, ptr @__zil_io_free_head\n\
  %has_free = icmp sge i32 %fh, 0\n\
  br i1 %has_free, label %pop_free, label %bump\n\
pop_free:\n\
  %fep = call ptr @__zil_io_slot_ptr_atomic(i32 %fh)\n\
  %fnp = getelementptr inbounds %__zil_io_entry, ptr %fep, i32 0, i32 11\n\
  %fnxt = load i32, ptr %fnp\n\
  store i32 %fnxt, ptr @__zil_io_free_head\n\
  br label %init_slot\n\
bump:\n\
  %cur = load i32, ptr @__zil_io_alloc_cur\n\
  %full = icmp sge i32 %cur, 1048576\n\
  br i1 %full, label %oom, label %ensure_chunk\n\
ensure_chunk:\n\
  %ci = lshr i32 %cur, 10\n\
  %ci64 = zext i32 %ci to i64\n\
  %cp = getelementptr inbounds [1024 x i64], ptr @__zil_io_chunks, i64 0, i64 %ci64\n\
  %ch_i = load atomic i64, ptr %cp acquire, align 8\n\
  %has_ch = icmp ne i64 %ch_i, 0\n\
  br i1 %has_ch, label %take_bump, label %alloc_chunk\n\
alloc_chunk:\n\
  %new_ch = call ptr @calloc(i64 1024, i64 128)\n\
  %ch_oom = icmp eq ptr %new_ch, null\n\
  br i1 %ch_oom, label %oom, label %pub_chunk\n\
pub_chunk:\n\
  %new_ci = ptrtoint ptr %new_ch to i64\n\
  store atomic i64 %new_ci, ptr %cp release, align 8\n\
  br label %take_bump\n\
take_bump:\n\
  %cur1 = add i32 %cur, 1\n\
  store i32 %cur1, ptr @__zil_io_alloc_cur\n\
  %bep = call ptr @__zil_io_slot_ptr_atomic(i32 %cur)\n\
  br label %init_slot\n\
init_slot:\n\
  %idx = phi i32 [ %fh, %pop_free ], [ %cur, %take_bump ]\n\
  %ep = phi ptr [ %fep, %pop_free ], [ %bep, %take_bump ]\n\
  call void @__zil_io_ent_lock(ptr %ep)\n\
  %fd_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 0\n\
  %gn_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 1\n\
  %rw_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 2\n\
  %rn_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 3\n\
  %ww_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 4\n\
  %wn_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 5\n\
  %rr_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 6\n\
  %wr_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 7\n\
  %in_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 8\n\
  %nb_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 10\n\
  %nf_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 11\n\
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
  store i32 -1, ptr %nb_p\n\
  store i32 -1, ptr %nf_p\n\
  call void @__zil_io_ent_unlock(ptr %ep)\n\
  ret i32 %idx\n\
oom:\n\
  ret i32 -1\n\
}\n\
define internal void @__zil_io_push_free_locked(i32 %idx) {\n\
entry:\n\
  %ep = call ptr @__zil_io_slot_ptr_atomic(i32 %idx)\n\
  %nf_p = getelementptr inbounds %__zil_io_entry, ptr %ep, i32 0, i32 11\n\
  %fh = load i32, ptr @__zil_io_free_head\n\
  store i32 %fh, ptr %nf_p\n\
  store i32 %idx, ptr @__zil_io_free_head\n\
  ret void\n\
}\n",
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
  br i1 %ready, label %get_ent, label %done\n\
get_ent:\n\
  %idx = sub i32 %sl_fast, 1\n\
  %ep = call ptr @__zil_io_slot_ptr_atomic(i32 %idx)\n\
  %ep_ok = icmp ne ptr %ep, null\n\
  br i1 %ep_ok, label %lock_ent, label %done\n\
lock_ent:\n\
  call void @__zil_io_ent_lock(ptr %ep)\n\
  %sl = load atomic i32, ptr %sl_p acquire, align 4\n\
  %still = icmp eq i32 %sl, %sl_fast\n\
  br i1 %still, label %do_detach, label %unlock\n\
do_detach:\n\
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
  call void @__zil_io_ent_unlock(ptr %ep)\n\
  ret void\n\
done:\n\
  ret void\n\
}}\n"
    );
}
