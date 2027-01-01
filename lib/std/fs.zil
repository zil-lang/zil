// Linux x86_64 POSIX filesystem convenience helpers built on std.io.
import std.io;

extern "C" fn access(path: u8^&, mode: i32) -> i32;
extern "C" fn unlink(path: u8^&) -> i32;
extern "C" fn stat(path: u8^&, buf: [u64; 18]~&) -> i32;
extern "C" fn mkdirat(dirfd: i32, path: u8^&, mode: u32) -> i32;
extern "C" fn rmdir(path: u8^&) -> i32;
extern "C" fn renameat(olddirfd: i32, oldpath: u8^&, newdirfd: i32, newpath: u8^&) -> i32;
extern "C" fn opendir(path: u8^&) -> c_handle;
extern "C" fn readdir(dirp: c_handle) -> c_handle;
extern "C" fn closedir(dirp: c_handle) -> i32;
extern "C" fn memcpy(dst: u8~&, src: c_handle, n: usize) -> c_handle;
extern "C" fn zil_glibc_errno_exchange(next: i32) -> i32;

pub enum RemoveError { InvalidPath, Allocation, InvalidResult, Remove, }
pub struct Metadata { pub size: i64, pub is_dir: bool, pub is_file: bool, }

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

// Atomically creates a brand-new file with explicit POSIX mode, writes all bytes, and checks close().
// Fails with io.Error.AlreadyExists if path already exists without modifying it.
// Ownership contract: once path is created in a shared namespace, write or close failure closes
// the descriptor and returns the error WITHOUT blindly unlinking path by name (preventing TOCTOU
// deletion of a concurrent replacement). A partial file may remain at path on mid-write failure;
// callers needing all-or-nothing publication should stage inside a private caller-owned directory.
pub fn write_bytes_new_mode(path: [u8]^, data: [u8]^, mode: i32) -> ()!io.Error {
    let file = io.create_new(path, mode)!;
    io.write_all(file^, data) match {
        .ok(_) => { return file.close(); }
        .err(e) => {
            let _ = file.close();
            return .err(e);
        }
    };
}

// Atomically creates a brand-new file (mode 0644), writes all bytes, and checks close().
// Follows the same non-blind-unlink ownership contract as write_bytes_new_mode.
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
