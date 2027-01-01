// Linux x86_64 POSIX filesystem convenience helpers built on std.io.
import std.io;

extern "C" fn access(path: u8^&, mode: i32) -> i32;
extern "C" fn unlink(path: u8^&) -> i32;
extern "C" fn stat(path: u8^&, buf: [u64; 18]~&) -> i32;
extern "C" fn fstatat(dirfd: i32, path: u8^&, buf: [u64; 18]~&, flags: i32) -> i32;
extern "C" fn linkat(olddirfd: i32, oldpath: u8^&, newdirfd: i32, newpath: u8^&, flags: i32) -> i32;
extern "C" fn mkdirat(dirfd: i32, path: u8^&, mode: u32) -> i32;
extern "C" fn rmdir(path: u8^&) -> i32;
extern "C" fn renameat(olddirfd: i32, oldpath: u8^&, newdirfd: i32, newpath: u8^&) -> i32;
extern "C" fn opendir(path: u8^&) -> c_handle;
extern "C" fn readdir(dirp: c_handle) -> c_handle;
extern "C" fn closedir(dirp: c_handle) -> i32;
extern "C" fn write(fd: i32, buffer: u8^&, count: i64) -> i64;
extern "C" fn close(fd: i32) -> i32;
extern "C" fn zil_posix_openat_mode(dirfd: i32, path: u8^&, flags: i32, mode: u32) -> i32;
extern "C" fn memcpy(dst: u8~&, src: c_handle, n: usize) -> c_handle;
extern "C" fn zil_glibc_errno_exchange(next: i32) -> i32;

pub enum RemoveError { InvalidPath, Allocation, InvalidResult, Remove, }
pub struct Metadata { pub size: i64, pub is_dir: bool, pub is_file: bool, }

// Exclusively owned uncommitted new file strictly backed by an anonymous Linux O_TMPFILE inode
// (pinned to its parent directory via O_PATH) and published atomically via linkat(/proc/self/fd/N)
// on commit(). Dropping or calling discard() before commit() closes the descriptors so the kernel
// reclaims the anonymous inode with zero directory residue and zero blind path unlink (zero TOCTOU).
// Never silently falls back to creating a visible partial file at path when O_TMPFILE or /proc/self/fd
// is unavailable; returns io.Error.Unsupported before creating any directory entry instead.
pub struct StagedFile {
    fd: i32,
    dirfd: i32,
    leaf: Vec<u8>,
}
impl Drop for StagedFile {
    fn drop(self: Self~) {
        if self.fd >= 0 {
            trust { let _ = close(self.fd); }
            self.fd = -1;
        }
        if self.dirfd >= 0 {
            trust { let _ = close(self.dirfd); }
            self.dirfd = -1;
        }
    }
}

struct DirStream { ptr: c_handle, }
impl Drop for DirStream { fn drop(self: Self~) { trust { closedir(self.ptr); } } }

fn c_path(path: [u8]^) -> Vec<u8>!RemoveError {
    if path.len() == 0 || path.len() == 9223372036854775807 { return .err(RemoveError.InvalidPath); }
    var at: i64 = 0;
    while at < path.len() {
        if path[at] == 0u8 { return .err(RemoveError.InvalidPath); }
        at += 1;
    }
    var encoded: Vec<u8> = Vec.new();
    if !encoded.reserve(path.len() + 1) { return .err(RemoveError.Allocation); }
    at = 0;
    while at < path.len() {
        encoded.try_push(path[at]) match {
            .ok(_) => {},
            .err(_) => { return .err(RemoveError.InvalidResult); }
        };
        at += 1;
    }
    encoded.try_push(0u8) match {
        .ok(_) => {},
        .err(_) => { return .err(RemoveError.InvalidResult); }
    };
    return encoded;
}

fn io_c_path(path: [u8]^) -> Vec<u8>!io.Error {
    if path.len() == 0 || path.len() == 9223372036854775807 { return .err(io.Error.InvalidPath); }
    var at: i64 = 0;
    while at < path.len() {
        if path[at] == 0u8 { return .err(io.Error.InvalidPath); }
        at += 1;
    }
    var encoded: Vec<u8> = Vec.new();
    if !encoded.reserve(path.len() + 1) { return .err(io.Error.Allocation); }
    at = 0;
    while at < path.len() {
        encoded.try_push(path[at]) match {
            .ok(_) => {},
            .err(_) => { return .err(io.Error.InvalidResult); }
        };
        at += 1;
    }
    encoded.try_push(0u8) match {
        .ok(_) => {},
        .err(_) => { return .err(io.Error.InvalidResult); }
    };
    return encoded;
}

fn copy_slice_from_c(dst: [u8]~, src: c_handle, n: usize) {
    trust { memcpy(dst[0]~, src, n); }
}

fn copy_from_c(dst: Vec<u8>~, src: c_handle, n: usize) {
    copy_slice_from_c(dst.as_mut_slice(), src, n);
}

fn ensure_scratch_len(scratch: Vec<u8>~, target: i64) -> bool {
    let cur = scratch.len();
    if cur < target {
        if !scratch.reserve(target) { return false; }
        var at = cur;
        while at < target {
            scratch.try_push(0u8) match {
                .ok(_) => {},
                .err(_) => { return false; }
            };
            at += 1;
        }
    }
    return true;
}

fn push_entry_growing(entries: Vec<Vec<u8>>~, item: Vec<u8>) -> ()!io.Error {
    let length = entries.len();
    let cap = entries.capacity();
    if length == cap {
        if cap > 4611686018427387903 { return .err(io.Error.Allocation); }
        var next: i64 = 8;
        if cap >= 8 { next = cap * 2; }
        if !entries.reserve(next) { return .err(io.Error.Allocation); }
    }
    entries.try_push(item) match {
        .ok(_) => { return (); },
        .err(_) => { return .err(io.Error.Allocation); }
    };
}

// Extracts d_name from a copied Linux x86_64 struct dirent (d_name at offset 19).
// Returns None for "." and "..", or Some(owned name) otherwise.
fn extract_dirent(scratch: Vec<u8>^, reclen: i64) -> Option<Vec<u8>>!io.Error {
    let view = scratch.as_slice();
    var nul: i64 = 19;
    while nul < reclen && view[nul] != 0u8 { nul += 1; }
    if nul >= reclen { return .err(io.Error.InvalidResult); }
    let name_len = nul - 19;
    if name_len == 1 && view[19] == 46u8 { return Option.<Vec<u8>>.None(); }
    if name_len == 2 && view[19] == 46u8 && view[20] == 46u8 { return Option.<Vec<u8>>.None(); }
    var item: Vec<u8> = Vec.new();
    if !item.reserve(name_len) { return .err(io.Error.Allocation); }
    var at: i64 = 0;
    while at < name_len {
        item.try_push(view[19 + at]) match {
            .ok(_) => {},
            .err(_) => { return .err(io.Error.InvalidResult); }
        };
        at += 1;
    }
    return Option.<Vec<u8>>.Some(item);
}

// Opens path for reading, reads all bytes into an owned Vec<u8>, and closes
// the descriptor on both success and error paths via File's Drop.
pub fn read_to_bytes(path: [u8]^) -> Vec<u8>!io.Error {
    let file = io.open_read(path)!;
    return io.read_to_end(file^, 9223372036854775807);
}

// Creates or truncates path (mode 0644), writes all bytes, and checks close().
pub fn write_bytes(path: [u8]^, data: [u8]^) -> ()!io.Error {
    let file = io.create_write(path, 420)!;
    io.write_all(file^, data) match {
        .ok(_) => { return file.close(); }
        .err(e) => {
            let _ = file.close();
            return .err(e);
        }
    };
}

fn format_proc_self_fd(fd: i32, buf: [u8; 32]~) -> bool {
    if fd < 0 { return false; }
    // "/proc/self/fd/"
    buf[0] = 47u8; buf[1] = 112u8; buf[2] = 114u8; buf[3] = 111u8; buf[4] = 99u8;
    buf[5] = 47u8; buf[6] = 115u8; buf[7] = 101u8; buf[8] = 108u8; buf[9] = 102u8;
    buf[10] = 47u8; buf[11] = 102u8; buf[12] = 100u8; buf[13] = 47u8;
    var digits: [u8; 12] = [0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8];
    var count: i64 = 0;
    if fd == 0 {
        digits[0] = 48u8;
        count = 1;
    } else {
        var cur = fd;
        while cur > 0 {
            digits[count] = u8(48 + (cur % 10));
            cur /= 10;
            count += 1;
        }
    }
    var out_i: i64 = 14;
    var d_i = count - 1;
    while d_i >= 0 {
        buf[out_i] = digits[d_i];
        out_i += 1;
        d_i -= 1;
    }
    buf[out_i] = 0u8;
    return true;
}

impl StagedFile {
    // Writes all bytes into the staged file descriptor, retrying short writes and EINTR.
    // On failure, the caller may drop StagedFile to discard the uncommitted anonymous inode
    // with zero directory residue and zero blind path unlink.
    pub fn write_all(self: Self^, data: [u8]^) -> ()!io.Error {
        if self.fd < 0 { return .err(io.Error.Write); }
        var at: i64 = 0;
        while at < data.len() {
            let remaining = data.len() - at;
            var written: i64 = 0;
            trust {
                zil_glibc_errno_exchange(0);
                written = write(self.fd, data[at]^, remaining);
            }
            if written < 0 {
                var err: i32 = 0;
                trust { err = zil_glibc_errno_exchange(0); }
                if err == 4 { continue; }
                return .err(io.Error.Write);
            }
            if written == 0 { return .err(io.Error.NoProgress); }
            if written > remaining { return .err(io.Error.InvalidResult); }
            at += written;
        }
        return ();
    }

    // Atomically publishes the staged anonymous inode at its target name via linkat(/proc/self/fd/N)
    // without overwriting any existing path, then closes both descriptors and disarms Drop.
    // Error contract:
    // - Pre-publish failure (target NOT published by this call; anonymous inode reclaimed):
    //   io.Error.AlreadyExists (EEXIST), io.Error.Unsupported (EOPNOTSUPP), or io.Error.Write.
    // - Post-publish close failure (linkat SUCCEEDED so target IS ALREADY PUBLISHED, then close(2)
    //   failed): io.Error.CloseAfterPublish. Callers must NOT blindly unlink(path) or assume an empty slot.
    pub fn commit(self: Self) -> ()!io.Error {
        var owned = self;
        let fd = owned.fd;
        let dirfd = owned.dirfd;
        owned.fd = -1;
        owned.dirfd = -1;
        if fd < 0 {
            if dirfd >= 0 { trust { let _ = close(dirfd); } }
            return ();
        }
        var proc_buf: [u8; 32] = [
            0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
            0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
            0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
            0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        ];
        if !format_proc_self_fd(fd, proc_buf~) {
            trust { let _ = close(fd); }
            if dirfd >= 0 { trust { let _ = close(dirfd); } }
            return .err(io.Error.InvalidResult);
        }
        let leaf_view = owned.leaf.as_slice();
        var rc: i32 = -1;
        var err: i32 = 0;
        // AT_FDCWD = -100, AT_SYMLINK_FOLLOW = 0x400 (1024).
        trust {
            zil_glibc_errno_exchange(0);
            rc = linkat(-100, proc_buf[0]^, dirfd, leaf_view[0]^, 1024);
            if rc != 0 { err = zil_glibc_errno_exchange(0); }
        }
        var close_rc: i32 = 0;
        trust { close_rc = close(fd); }
        if dirfd >= 0 { trust { let _ = close(dirfd); } }
        if rc != 0 {
            // EEXIST = 17 on Linux x86_64: concurrent writer created path first.
            if err == 17 { return .err(io.Error.AlreadyExists); }
            // EOPNOTSUPP = 95 on Linux x86_64: filesystem rejected hard-linking anonymous inode.
            if err == 95 { return .err(io.Error.Unsupported); }
            return .err(io.Error.Write);
        }
        if close_rc != 0 { return .err(io.Error.CloseAfterPublish); }
        return ();
    }

    // Explicitly discards an uncommitted StagedFile by closing both descriptors without publishing.
    // The kernel reclaims the anonymous O_TMPFILE inode with zero directory residue and zero unlink.
    // Surfaces io.Error.Write if close(fd) failed; consumes StagedFile by value and disarms Drop.
    pub fn discard(self: Self) -> ()!io.Error {
        var owned = self;
        let fd = owned.fd;
        let dirfd = owned.dirfd;
        owned.fd = -1;
        owned.dirfd = -1;
        var close_rc: i32 = 0;
        if fd >= 0 { trust { close_rc = close(fd); } }
        if dirfd >= 0 { trust { let _ = close(dirfd); } }
        if close_rc != 0 { return .err(io.Error.Write); }
        return ();
    }
}

// Opens a strictly anonymous uncommitted staged new file pinned to path's parent directory.
// Opens the parent directory with O_PATH | O_DIRECTORY | O_CLOEXEC (requiring only search 'x'
// permission so execute+write-only 0300 directories work identically to openat(O_CREAT|O_EXCL)).
// Fails fast with io.Error.AlreadyExists if path already exists (including symlinks/dirs).
// Requires Linux O_TMPFILE and /proc/self/fd; if unsupported, fails with io.Error.Unsupported
// BEFORE creating any directory entry at path (never silently falls back to a visible partial file).
// Compatibility path for non-O_TMPFILE filesystems: use std.io.create_new + io.write_all + file.close()
// or a caller-owned private staging directory (0700) + fs.rename.
pub fn create_staged_new(path: [u8]^, mode: i32) -> StagedFile!io.Error {
    if path.len() == 0 || path.len() == 9223372036854775807 { return .err(io.Error.InvalidPath); }
    var last_slash: i64 = -1;
    var at: i64 = 0;
    while at < path.len() {
        let b = path[at];
        if b == 0u8 { return .err(io.Error.InvalidPath); }
        if b == 47u8 { last_slash = at; }
        at += 1;
    }
    if mode < 0 { return .err(io.Error.Open); }

    let leaf_start = last_slash + 1;
    let leaf_len = path.len() - leaf_start;
    let is_dot_leaf = (leaf_len == 1 && path[leaf_start] == 46u8)
        || (leaf_len == 2 && path[leaf_start] == 46u8 && path[leaf_start + 1] == 46u8);
    if leaf_len == 0 || is_dot_leaf {
        let full = io_c_path(path)!;
        let full_view = full.as_slice();
        var raw = [0u64, 0u64, 0u64, 0u64, 0u64, 0u64,
                   0u64, 0u64, 0u64, 0u64, 0u64, 0u64,
                   0u64, 0u64, 0u64, 0u64, 0u64, 0u64];
        var st_rc: i32 = -1;
        // AT_FDCWD = -100, AT_SYMLINK_NOFOLLOW = 0x100 (256).
        trust { st_rc = fstatat(-100, full_view[0]^, raw~, 256); }
        if st_rc == 0 { return .err(io.Error.AlreadyExists); }
        return .err(io.Error.Open);
    }

    let c_parent = if last_slash < 0 {
        io_c_path(".")!
    } else if last_slash == 0 {
        io_c_path("/")!
    } else {
        io_c_path(path[0..last_slash]^)!
    };
    let c_leaf = io_c_path(path[leaf_start..path.len()]^)!;
    let parent_view = c_parent.as_slice();
    let leaf_view = c_leaf.as_slice();

    // Open and pin parent directory with O_PATH (2097152) | O_DIRECTORY (65536) | O_CLOEXEC (524288)
    // = 2686976 (0x290000). O_PATH requires only search ('x') permission, preserving 0300 directories.
    var dirfd: i32 = -1;
    var dir_err: i32 = 0;
    loop {
        trust {
            zil_glibc_errno_exchange(0);
            dirfd = zil_posix_openat_mode(-100, parent_view[0]^, 2686976, 0u32);
            if dirfd < 0 { dir_err = zil_glibc_errno_exchange(0); }
        }
        if dirfd < 0 {
            if dir_err == 4 { continue; }
            return .err(io.Error.Open);
        }
        break;
    }

    // Fast pre-check so existing files, directories, and dangling symlinks fail immediately.
    var st_raw = [0u64, 0u64, 0u64, 0u64, 0u64, 0u64,
                  0u64, 0u64, 0u64, 0u64, 0u64, 0u64,
                  0u64, 0u64, 0u64, 0u64, 0u64, 0u64];
    var pre_rc: i32 = -1;
    trust { pre_rc = fstatat(dirfd, leaf_view[0]^, st_raw~, 256); }
    if pre_rc == 0 {
        trust { let _ = close(dirfd); }
        return .err(io.Error.AlreadyExists);
    }

    // Verify /proc/self/fd is mounted before creating an anonymous inode so commit() can publish it.
    let proc_dir: [u8; 14] = [
        47u8, 112u8, 114u8, 111u8, 99u8, 47u8, 115u8, 101u8,
        108u8, 102u8, 47u8, 102u8, 100u8, 0u8,
    ];
    var proc_ok: i32 = -1;
    trust { proc_ok = access(proc_dir[0]^, 0); }
    if proc_ok != 0 {
        trust { let _ = close(dirfd); }
        return .err(io.Error.Unsupported);
    }

    // Create anonymous O_TMPFILE in dirfd: O_WRONLY(1) | O_TMPFILE(4259840) | O_CLOEXEC(524288) = 4784129.
    let dot: [u8; 2] = [46u8, 0u8];
    var fd: i32 = -1;
    var err: i32 = 0;
    loop {
        trust {
            zil_glibc_errno_exchange(0);
            fd = zil_posix_openat_mode(dirfd, dot[0]^, 4784129, u32(mode));
            if fd < 0 { err = zil_glibc_errno_exchange(0); }
        }
        if fd < 0 {
            if err == 4 { continue; }
            break;
        }
        return StagedFile { fd: fd, dirfd: dirfd, leaf: c_leaf };
    }

    trust { let _ = close(dirfd); }
    // EOPNOTSUPP=95, EISDIR=21, EINVAL=22: filesystem lacks O_TMPFILE support.
    // Fail strictly before creating any target entry; never silently expose a partial file.
    if err == 95 || err == 21 || err == 22 { return .err(io.Error.Unsupported); }
    return .err(io.Error.Open);
}

// Atomically creates a brand-new file with explicit POSIX mode, writes all bytes, publishes via
// linkat (never overwriting existing paths), and checks close().
// - On unsupported filesystems (no O_TMPFILE or /proc/self/fd), returns io.Error.Unsupported BEFORE
//   creating any target entry (use std.io.create_new or a private staging directory as the explicit
//   compatibility path).
// - On pre-publish write or link failure, returns io.Error.Write (or io.Error.AlreadyExists on race)
//   while Drop lets the kernel reclaim the anonymous inode with zero residue and zero blind unlink.
// - If linkat publishes the target and close(2) then fails, returns io.Error.CloseAfterPublish so
//   callers know the path is already published and must not blindly unlink or assume an empty slot.
pub fn write_bytes_new_mode(path: [u8]^, data: [u8]^, mode: i32) -> ()!io.Error {
    let staged = create_staged_new(path, mode)!;
    staged.write_all(data)!;
    return staged.commit();
}

// Atomically creates a brand-new file (mode 0644), writes all bytes, publishes atomically,
// and checks close(). Shares the exact strict StagedFile ownership and error contract.
pub fn write_bytes_new(path: [u8]^, data: [u8]^) -> ()!io.Error {
    return write_bytes_new_mode(path, data, 420);
}

// Returns true iff path exists (F_OK = 0); returns false on empty path or embedded NUL.
pub fn exists(path: [u8]^) -> bool {
    c_path(path) match {
        .err(_) => { return false; },
        .ok(name) => {
            let view = name.as_slice();
            var status: i32 = -1;
            trust { status = access(view[0]^, 0); }
            return status == 0;
        }
    };
}

// Removes a file via POSIX unlink(2).
pub fn remove_file(path: [u8]^) -> ()!RemoveError {
    let name = c_path(path)!;
    let view = name.as_slice();
    var status: i32 = -1;
    trust { status = unlink(view[0]^); }
    if status != 0 { return .err(RemoveError.Remove); }
    return ();
}

// Queries Linux x86_64 POSIX stat(2) metadata (144-byte struct stat:
// st_mode u32 at offset 24 -> raw[3] low 32 bits; st_size i64 at offset 48 -> raw[6]).
pub fn metadata(path: [u8]^) -> Metadata!io.Error {
    let name = io_c_path(path)!;
    let view = name.as_slice();
    var raw = [0u64, 0u64, 0u64, 0u64, 0u64, 0u64,
               0u64, 0u64, 0u64, 0u64, 0u64, 0u64,
               0u64, 0u64, 0u64, 0u64, 0u64, 0u64];
    var status: i32 = -1;
    trust { status = stat(view[0]^, raw~); }
    if status != 0 { return .err(io.Error.Read); }
    let mode = u32(raw[3] % 4294967296u64);
    // S_IFMT = 0o170000 (bits 12..15); S_IFDIR = 0o040000 (4); S_IFREG = 0o100000 (8).
    let kind = (mode / 4096u32) % 16u32;
    if raw[6] > 9223372036854775807u64 { return .err(io.Error.InvalidResult); }
    let size = i64(raw[6]);
    return Metadata { size: size, is_dir: kind == 4u32, is_file: kind == 8u32 };
}

// Returns true iff path exists and refers to a directory.
pub fn is_dir(path: [u8]^) -> bool {
    metadata(path) match {
        .err(_) => { return false; },
        .ok(meta) => { return meta.is_dir; }
    };
}

// Returns true iff path exists and refers to a regular file.
pub fn is_file(path: [u8]^) -> bool {
    metadata(path) match {
        .err(_) => { return false; },
        .ok(meta) => { return meta.is_file; }
    };
}

// Returns the size in bytes reported by stat(2) for path.
pub fn file_size(path: [u8]^) -> i64!io.Error {
    let meta = metadata(path)!;
    return meta.size;
}

// Creates a single directory with mode 0o755 via POSIX mkdirat(AT_FDCWD, ...).
pub fn mkdir(path: [u8]^) -> ()!io.Error {
    let name = io_c_path(path)!;
    let view = name.as_slice();
    var status: i32 = -1;
    // AT_FDCWD = -100, mode 0o755 = 493 on Linux x86_64.
    trust { status = mkdirat(-100, view[0]^, 493u32); }
    if status != 0 { return .err(io.Error.Write); }
    return ();
}

// Creates a directory and all missing parent components iteratively.
// Succeeds if the target directory already exists; fails if a component is a non-directory.
pub fn mkdir_all(path: [u8]^) -> ()!io.Error {
    if path.len() == 0 || path.len() == 9223372036854775807 { return .err(io.Error.InvalidPath); }
    var check: i64 = 0;
    while check < path.len() {
        if path[check] == 0u8 { return .err(io.Error.InvalidPath); }
        check += 1;
    }
    var at: i64 = 1;
    while at <= path.len() {
        if at == path.len() || path[at] == 47u8 {
            if path[at - 1] != 47u8 {
                let prefix = path[0..at]^;
                if !is_dir(prefix) {
                    let name = io_c_path(prefix)!;
                    let view = name.as_slice();
                    var status: i32 = -1;
                    var err: i32 = 0;
                    trust {
                        zil_glibc_errno_exchange(0);
                        status = mkdirat(-100, view[0]^, 493u32);
                        err = zil_glibc_errno_exchange(0);
                    }
                    if status != 0 {
                        // EEXIST = 17 on Linux x86_64: allow concurrent directory creation.
                        if !(err == 17 && is_dir(prefix)) { return .err(io.Error.Write); }
                    }
                }
            }
        }
        at += 1;
    }
    if !is_dir(path) { return .err(io.Error.Write); }
    return ();
}

// Removes an empty directory via POSIX rmdir(2).
pub fn remove_dir(path: [u8]^) -> ()!io.Error {
    let name = io_c_path(path)!;
    let view = name.as_slice();
    var status: i32 = -1;
    trust { status = rmdir(view[0]^); }
    if status != 0 { return .err(io.Error.Write); }
    return ();
}

// Renames a file or directory via POSIX renameat(AT_FDCWD, ..., AT_FDCWD, ...).
pub fn rename(from: [u8]^, to: [u8]^) -> ()!io.Error {
    let c_from = io_c_path(from)!;
    let c_to = io_c_path(to)!;
    let from_view = c_from.as_slice();
    let to_view = c_to.as_slice();
    var status: i32 = -1;
    trust { status = renameat(-100, from_view[0]^, -100, to_view[0]^); }
    if status != 0 { return .err(io.Error.Write); }
    return ();
}

// Reads directory entry names (skipping "." and "..") into an owned Vec<Vec<u8>>.
// The POSIX DIR stream is always closed by DirStream's Drop on every exit path.
pub fn read_dir(path: [u8]^) -> Vec<Vec<u8>>!io.Error {
    let name = io_c_path(path)!;
    let view = name.as_slice();
    var ptr = c_null();
    trust { ptr = opendir(view[0]^); }
    if ptr == c_null() { return .err(io.Error.Open); }
    let dir = DirStream { ptr: ptr };
    var entries: Vec<Vec<u8>> = Vec.new();
    var scratch: Vec<u8> = Vec.new();
    loop {
        var entry = c_null();
        var err: i32 = 0;
        trust {
            zil_glibc_errno_exchange(0);
            entry = readdir(dir.ptr);
            err = zil_glibc_errno_exchange(0);
        }
        if entry == c_null() {
            if err != 0 { return .err(io.Error.Read); }
            break;
        }
        // Linux x86_64 struct dirent: d_ino(8) + d_off(8) + d_reclen(2) + d_type(1) = 19 bytes.
        var hdr = [0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
                   0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8];
        trust { memcpy(hdr[0]~, entry, 19usize); }
        let reclen: i64 = i64(hdr[16]) + i64(hdr[17]) * 256;
        if reclen <= 19 { return .err(io.Error.InvalidResult); }
        if !ensure_scratch_len(scratch~, reclen) { return .err(io.Error.Allocation); }
        copy_from_c(scratch~, entry, usize(reclen));
        extract_dirent(scratch^, reclen)! match {
            Option.None() => {},
            Option.Some(item) => {
                push_entry_growing(entries~, item)!
            }
        };
    }
    return entries;
}
