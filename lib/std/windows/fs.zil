// Windows x64 Unicode filesystem helpers via Win32 kernel32.dll (*W APIs), built on std.io.
// All public APIs accept and return strict UTF-8; UTF-8 <-> UTF-16LE conversion occurs
// uniformly at the Win32 system boundary.
import std.io;
import std.utf8;

struct Win32FileAttrData {
    dw_file_attributes: u32,
    ft_creation_lo: u32,
    ft_creation_hi: u32,
    ft_access_lo: u32,
    ft_access_hi: u32,
    ft_write_lo: u32,
    ft_write_hi: u32,
    n_file_size_high: u32,
    n_file_size_low: u32,
}

extern "C" fn GetFileAttributesW(path: u8^&) -> u32;
extern "C" fn DeleteFileW(path: u8^&) -> i32;
extern "C" fn GetFileAttributesExW(path: u8^&, info_level: i32, info: Win32FileAttrData~&) -> i32;
extern "C" fn CreateDirectoryW(path: u8^&, security_attrs: c_handle) -> i32;
extern "C" fn RemoveDirectoryW(path: u8^&) -> i32;
extern "C" fn MoveFileExW(from: u8^&, to: u8^&, flags: u32) -> i32;
extern "C" fn FindFirstFileW(pattern: u8^&, find_data: u8~&) -> i64;
extern "C" fn FindNextFileW(handle: i64, find_data: u8~&) -> i32;
extern "C" fn FindClose(handle: i64) -> i32;
extern "C" fn CreateFileW(
    path: u8^&,
    desired_access: u32,
    share_mode: u32,
    security_attrs: c_handle,
    creation_disposition: u32,
    flags_and_attrs: u32,
    template_file: c_handle,
) -> c_handle;
extern "C" fn WriteFile(
    handle: c_handle,
    buffer: u8^&,
    bytes_to_write: u32,
    bytes_written: u32~&,
    overlapped: c_handle,
) -> i32;
extern "C" fn SetFileInformationByHandle(
    handle: c_handle,
    info_class: i32,
    info: u8^&,
    buf_size: u32,
) -> i32;
extern "C" fn CloseHandle(handle: c_handle) -> i32;
extern "C" fn GetLastError() -> u32;

pub enum RemoveError { InvalidPath, Allocation, InvalidResult, Remove, }
pub struct Metadata { pub size: i64, pub is_dir: bool, pub is_file: bool, }

fn win32_invalid_handle() -> c_handle {
    // INVALID_HANDLE_VALUE = (HANDLE)(LONG_PTR)-1 on Windows x64.
    var raw: i64 = -1;
    trust { return (raw.^&.cast.<c_handle>()).*; }
}

// Exclusively owned uncommitted new file backed by CreateFileW(CREATE_NEW, GENERIC_WRITE|DELETE,
// dwShareMode = 0). No other process can open, rename, or replace the file while the handle is live.
// Dropping without commit() or calling discard() marks deletion directly on the open kernel HANDLE via
// SetFileInformationByHandle (zero DeleteFileW, zero TOCTOU) before closing it.
// Note: Unlike Linux O_TMPFILE, Windows creates the exclusive directory entry during CreateFileW; if
// BOTH FileDispositionInfoEx and FileDispositionInfo fail on the handle (e.g. non-NTFS/remote volumes),
// zero-residue cannot be promised because stdlib never falls back to blind DeleteFileW(path). Call
// discard() explicitly when visibility into handle-disposition failure is required.
pub struct StagedFile { h: c_handle, }
fn discard_staged_handle(h: c_handle) -> bool {
    // Prefer FileDispositionInfoEx (21) with FILE_DISPOSITION_DELETE (1) |
    // FILE_DISPOSITION_POSIX_SEMANTICS (2) = 3; fall back to FileDispositionInfo (4).
    var ex_buf: [u8; 4] = [3u8, 0u8, 0u8, 0u8];
    var disp_ok: i32 = 0;
    trust { disp_ok = SetFileInformationByHandle(h, 21, ex_buf[0]^, 4u32); }
    if disp_ok == 0 {
        var disp_buf: [u8; 1] = [1u8];
        trust { disp_ok = SetFileInformationByHandle(h, 4, disp_buf[0]^, 1u32); }
    }
    var close_ok: i32 = 0;
    trust { close_ok = CloseHandle(h); }
    return disp_ok != 0 && close_ok != 0;
}
impl Drop for StagedFile {
    fn drop(self: Self~) {
        if self.h != c_null() {
            let h = self.h;
            self.h = c_null();
            let _ = discard_staged_handle(h);
        }
    }
}

struct FindHandle { h: i64, }
impl Drop for FindHandle { fn drop(self: Self~) { if self.h != -1 { trust { FindClose(self.h); } } } }

fn is_sep(b: u8) -> bool {
    return b == 47u8 || b == 92u8;
}

fn is_ascii_alpha(b: u8) -> bool {
    return (b >= 65u8 && b <= 90u8) || (b >= 97u8 && b <= 122u8);
}

fn push_u16_le_io(buf: Vec<u8>~, unit: i32) -> ()!io.Error {
    buf.try_push(u8(unit % 256)) match {
        .ok(_) => {},
        .err(_) => { return .err(io.Error.InvalidResult); }
    };
    buf.try_push(u8(unit / 256)) match {
        .ok(_) => {},
        .err(_) => { return .err(io.Error.InvalidResult); }
    };
    return ();
}

fn push_u16_le_rm(buf: Vec<u8>~, unit: i32) -> ()!RemoveError {
    buf.try_push(u8(unit % 256)) match {
        .ok(_) => {},
        .err(_) => { return .err(RemoveError.InvalidResult); }
    };
    buf.try_push(u8(unit / 256)) match {
        .ok(_) => {},
        .err(_) => { return .err(RemoveError.InvalidResult); }
    };
    return ();
}

fn remove_wpath(path: [u8]^) -> Vec<u8>!RemoveError {
    if path.len() == 0 || path.len() > 4611686018427387900 { return .err(RemoveError.InvalidPath); }
    var encoded: Vec<u8> = Vec.new();
    if !encoded.reserve((path.len() + 1) * 2) { return .err(RemoveError.Allocation); }
    var at: i64 = 0;
    while at < path.len() {
        let s = utf8.decode(path, at);
        if s.status != 1 || s.value == 0 { return .err(RemoveError.InvalidPath); }
        if s.value < 65536 {
            push_u16_le_rm(encoded~, s.value)!;
        } else {
            let adj = s.value - 65536;
            push_u16_le_rm(encoded~, 55296 + (adj / 1024))!;
            push_u16_le_rm(encoded~, 56320 + (adj % 1024))!;
        }
        at = s.next;
    }
    push_u16_le_rm(encoded~, 0)!;
    return encoded;
}

fn io_wpath(path: [u8]^) -> Vec<u8>!io.Error {
    if path.len() == 0 || path.len() > 4611686018427387900 { return .err(io.Error.InvalidPath); }
    var encoded: Vec<u8> = Vec.new();
    if !encoded.reserve((path.len() + 1) * 2) { return .err(io.Error.Allocation); }
    var at: i64 = 0;
    while at < path.len() {
        let s = utf8.decode(path, at);
        if s.status != 1 || s.value == 0 { return .err(io.Error.InvalidPath); }
        if s.value < 65536 {
            push_u16_le_io(encoded~, s.value)!;
        } else {
            let adj = s.value - 65536;
            push_u16_le_io(encoded~, 55296 + (adj / 1024))!;
            push_u16_le_io(encoded~, 56320 + (adj % 1024))!;
        }
        at = s.next;
    }
    push_u16_le_io(encoded~, 0)!;
    return encoded;
}

fn make_search_pattern(path: [u8]^) -> Vec<u8>!io.Error {
    if path.len() == 0 || path.len() > 4611686018427387898 { return .err(io.Error.InvalidPath); }
    let need_sep = !is_sep(path[path.len() - 1]);
    var extra: i64 = 2;
    if need_sep { extra = 3; }
    var out: Vec<u8> = Vec.new();
    if !out.reserve((path.len() + extra) * 2) { return .err(io.Error.Allocation); }
    var at: i64 = 0;
    while at < path.len() {
        let s = utf8.decode(path, at);
        if s.status != 1 || s.value == 0 { return .err(io.Error.InvalidPath); }
        if s.value < 65536 {
            push_u16_le_io(out~, s.value)!;
        } else {
            let adj = s.value - 65536;
            push_u16_le_io(out~, 55296 + (adj / 1024))!;
            push_u16_le_io(out~, 56320 + (adj % 1024))!;
        }
        at = s.next;
    }
    if need_sep {
        push_u16_le_io(out~, 92)!;
    }
    // '*' = 42
    push_u16_le_io(out~, 42)!;
    push_u16_le_io(out~, 0)!;
    return out;
}

// WIN32_FIND_DATAW is 592 bytes on x64 (cFileName[260] WCHARs at byte offset 44..564).
fn alloc_find_buf() -> Vec<u8>!io.Error {
    var buf: Vec<u8> = Vec.new();
    if !buf.reserve(608) { return .err(io.Error.Allocation); }
    var i: i64 = 0;
    while i < 608 {
        buf.try_push(0u8) match {
            .ok(_) => {},
            .err(_) => { return .err(io.Error.InvalidResult); }
        };
        i += 1;
    }
    return buf;
}

fn find_first_into(pattern: [u8]^, buf: Vec<u8>~) -> i64 {
    let dst = buf.as_mut_slice();
    var h: i64 = -1;
    trust { h = FindFirstFileW(pattern[0]^, dst[0]~); }
    return h;
}

fn find_next_into(handle: i64, buf: Vec<u8>~) -> i32 {
    let dst = buf.as_mut_slice();
    var ok: i32 = 0;
    trust { ok = FindNextFileW(handle, dst[0]~); }
    return ok;
}

fn read_u16_le(view: [u8]^, byte_offset: i64) -> i32 {
    return i32(view[byte_offset]) + i32(view[byte_offset + 1]) * 256;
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

// Extracts cFileName from WIN32_FIND_DATAW (offset 44, max 260 WCHARs) and decodes
// UTF-16LE into guaranteed valid UTF-8, skipping "." and "..".
fn extract_find_name(buf: Vec<u8>^) -> Option<Vec<u8>>!io.Error {
    let view = buf.as_slice();
    var units: i64 = 0;
    while units < 260 && read_u16_le(view, 44 + units * 2) != 0 {
        units += 1;
    }
    if units >= 260 { return .err(io.Error.InvalidResult); }
    if units == 1 && read_u16_le(view, 44) == 46 {
        return Option.<Vec<u8>>.None();
    }
    if units == 2 && read_u16_le(view, 44) == 46 && read_u16_le(view, 46) == 46 {
        return Option.<Vec<u8>>.None();
    }
    var item: Vec<u8> = Vec.new();
    if !item.reserve(units * 3) { return .err(io.Error.Allocation); }
    var enc: [u8; 4] = [0u8, 0u8, 0u8, 0u8];
    var i: i64 = 0;
    while i < units {
        let u1 = read_u16_le(view, 44 + i * 2);
        var scalar: i32 = u1;
        if u1 >= 55296 && u1 <= 56319 {
            if i + 1 >= units { return .err(io.Error.InvalidResult); }
            let u2 = read_u16_le(view, 44 + (i + 1) * 2);
            if u2 < 56320 || u2 > 57343 { return .err(io.Error.InvalidResult); }
            scalar = 65536 + (u1 - 55296) * 1024 + (u2 - 56320);
            i += 2;
        } else if u1 >= 56320 && u1 <= 57343 {
            return .err(io.Error.InvalidResult);
        } else {
            i += 1;
        }
        let width = utf8.encode(scalar, enc[..]~);
        if width <= 0 { return .err(io.Error.InvalidResult); }
        var k: i64 = 0;
        while k < width {
            item.try_push(enc[k]) match {
                .ok(_) => {},
                .err(_) => { return .err(io.Error.InvalidResult); }
            };
            k += 1;
        }
    }
    return Option.<Vec<u8>>.Some(item);
}

// Opens path for reading, reads all bytes into an owned Vec<u8>, and closes
// the descriptor on both success and error paths via File's Drop.
pub fn read_to_bytes(path: [u8]^) -> Vec<u8>!io.Error {
    let file = io.open_read(path)!;
    return io.read_to_end(file^, 9223372036854775807);
}

// Creates or truncates path, writes all bytes, and checks close().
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

impl StagedFile {
    // Writes all bytes to the exclusively owned Win32 file handle.
    // On failure, dropping StagedFile marks deletion directly on the open HANDLE before closing,
    // leaving zero partial-file residue and zero blind DeleteFileW(path) TOCTOU risk.
    pub fn write_all(self: Self^, data: [u8]^) -> ()!io.Error {
        if self.h == c_null() { return .err(io.Error.Write); }
        var at: i64 = 0;
        while at < data.len() {
            var chunk = data.len() - at;
            if chunk > 1073741824 { chunk = 1073741824; }
            var written: u32 = 0u32;
            var ok: i32 = 0;
            trust { ok = WriteFile(self.h, data[at]^, u32(chunk), written~, c_null()); }
            if ok == 0 { return .err(io.Error.Write); }
            if written == 0u32 { return .err(io.Error.NoProgress); }
            let w64 = i64(written);
            if w64 > chunk { return .err(io.Error.InvalidResult); }
            at += w64;
        }
        return ();
    }

    // Commits the staged file by disarming delete-on-drop and closing the Win32 HANDLE
    // with error checking. If CloseHandle fails after writes succeeded, returns
    // io.Error.CloseAfterPublish because the file entry already exists at path (callers
    // must not blindly DeleteFileW or assume an empty slot). Consumes StagedFile by value.
    pub fn commit(self: Self) -> ()!io.Error {
        var owned = self;
        let h = owned.h;
        owned.h = c_null();
        if h == c_null() { return (); }
        var ok: i32 = 0;
        trust { ok = CloseHandle(h); }
        if ok == 0 { return .err(io.Error.CloseAfterPublish); }
        return ();
    }

    // Explicitly discards an uncommitted StagedFile by marking deletion on the open HANDLE
    // via SetFileInformationByHandle (FileDispositionInfoEx, falling back to FileDispositionInfo)
    // and closing it. Never calls DeleteFileW(path). Returns io.Error.Write if BOTH handle
    // dispositions failed or CloseHandle failed (in which case a partial entry may remain).
    // Consumes StagedFile by value and disarms Drop.
    pub fn discard(self: Self) -> ()!io.Error {
        var owned = self;
        let h = owned.h;
        owned.h = c_null();
        if h == c_null() { return (); }
        if !discard_staged_handle(h) { return .err(io.Error.Write); }
        return ();
    }
}

// Atomically creates an exclusively owned uncommitted new file via Win32
// CreateFileW(CREATE_NEW, GENERIC_WRITE | DELETE, dwShareMode = 0).
// Fails with io.Error.AlreadyExists if path already exists (including existing directories).
// While live, dwShareMode = 0 prevents concurrent processes from opening, renaming, or deleting
// the file; dropping without commit() or calling discard() marks deletion on the open kernel HANDLE
// (zero DeleteFileW, zero TOCTOU). Note: if both FileDispositionInfoEx and FileDispositionInfo fail
// on an unusual filesystem, zero-residue cannot be promised; use discard() to observe cleanup failure.
pub fn create_staged_new(path: [u8]^, mode: i32) -> StagedFile!io.Error {
    if mode < 0 { return .err(io.Error.Open); }
    let wpath = io_wpath(path)!;
    let view = wpath.as_slice();
    let invalid_h = win32_invalid_handle();
    var h = invalid_h;
    // GENERIC_WRITE (0x40000000) | DELETE (0x00010000) = 1073807360;
    // dwShareMode = 0 (exclusive); CREATE_NEW = 1; FILE_ATTRIBUTE_NORMAL = 128.
    trust {
        h = CreateFileW(view[0]^, 1073807360u32, 0u32, c_null(), 1u32, 128u32, c_null());
    }
    if h == invalid_h || h == c_null() {
        var err: u32 = 0u32;
        trust { err = GetLastError(); }
        // ERROR_FILE_EXISTS = 80, ERROR_ALREADY_EXISTS = 183.
        if err == 80u32 || err == 183u32 { return .err(io.Error.AlreadyExists); }
        // ERROR_ACCESS_DENIED = 5 can occur when path is an existing directory.
        if err == 5u32 {
            var attrs: u32 = 4294967295u32;
            trust { attrs = GetFileAttributesW(view[0]^); }
            if attrs != 4294967295u32 && ((attrs / 16u32) % 2u32) != 0u32 {
                return .err(io.Error.AlreadyExists);
            }
        }
        return .err(io.Error.Open);
    }
    return StagedFile { h: h };
}

// Atomically creates an exclusively owned brand-new file (mode >= 0 validated for cross-platform
// parity), writes all bytes, and commits with checked CloseHandle.
// - On write failure, Drop marks deletion directly on the open HANDLE (dwShareMode = 0, zero
//   DeleteFileW, zero TOCTOU); if both Win32 handle-disposition APIs fail on an unsupported volume,
//   a partial file may remain (use StagedFile.discard() explicitly to observe cleanup errors).
// - If CloseHandle fails after writes succeeded, returns io.Error.CloseAfterPublish.
pub fn write_bytes_new_mode(path: [u8]^, data: [u8]^, mode: i32) -> ()!io.Error {
    let staged = create_staged_new(path, mode)!;
    staged.write_all(data)!;
    return staged.commit();
}

// Atomically creates a brand-new file, writes all bytes, and commits with checked CloseHandle.
// Shares the exact StagedFile ownership and error contract.
pub fn write_bytes_new(path: [u8]^, data: [u8]^) -> ()!io.Error {
    return write_bytes_new_mode(path, data, 420);
}

// Returns true iff path exists; returns false on empty path, embedded NUL, or invalid UTF-8.
pub fn exists(path: [u8]^) -> bool {
    remove_wpath(path) match {
        .err(_) => { return false; },
        .ok(wpath) => {
            let view = wpath.as_slice();
            var attrs: u32 = 4294967295u32;
            trust { attrs = GetFileAttributesW(view[0]^); }
            // INVALID_FILE_ATTRIBUTES = 0xFFFFFFFF (4294967295)
            return attrs != 4294967295u32;
        }
    };
}

// Removes a file via Win32 DeleteFileW.
pub fn remove_file(path: [u8]^) -> ()!RemoveError {
    let wpath = remove_wpath(path)!;
    let view = wpath.as_slice();
    var ok: i32 = 0;
    trust { ok = DeleteFileW(view[0]^); }
    if ok == 0 { return .err(RemoveError.Remove); }
    return ();
}

// Queries Win32 GetFileAttributesExW metadata.
pub fn metadata(path: [u8]^) -> Metadata!io.Error {
    let wpath = io_wpath(path)!;
    let view = wpath.as_slice();
    var info = Win32FileAttrData {
        dw_file_attributes: 0u32,
        ft_creation_lo: 0u32,
        ft_creation_hi: 0u32,
        ft_access_lo: 0u32,
        ft_access_hi: 0u32,
        ft_write_lo: 0u32,
        ft_write_hi: 0u32,
        n_file_size_high: 0u32,
        n_file_size_low: 0u32,
    };
    var ok: i32 = 0;
    trust { ok = GetFileAttributesExW(view[0]^, 0, info~); }
    if ok == 0 { return .err(io.Error.Read); }
    // FILE_ATTRIBUTE_DIRECTORY = 0x10 (16)
    let is_dir_flag = ((info.dw_file_attributes / 16u32) % 2u32) != 0u32;
    let raw_size = u64(info.n_file_size_high) * 4294967296u64 + u64(info.n_file_size_low);
    if raw_size > 9223372036854775807u64 { return .err(io.Error.InvalidResult); }
    let size = i64(raw_size);
    return Metadata { size: size, is_dir: is_dir_flag, is_file: !is_dir_flag };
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

// Returns the size in bytes reported by Win32 metadata for path.
pub fn file_size(path: [u8]^) -> i64!io.Error {
    let meta = metadata(path)!;
    return meta.size;
}

// Creates a single directory via Win32 CreateDirectoryW.
pub fn mkdir(path: [u8]^) -> ()!io.Error {
    let wpath = io_wpath(path)!;
    let view = wpath.as_slice();
    var ok: i32 = 0;
    trust { ok = CreateDirectoryW(view[0]^, c_null()); }
    if ok == 0 { return .err(io.Error.Write); }
    return ();
}

// Creates a directory and all missing parent components iteratively.
// Succeeds if the target directory already exists; fails if a component is a non-directory.
pub fn mkdir_all(path: [u8]^) -> ()!io.Error {
    let _validated = io_wpath(path)!;
    var start: i64 = 1;
    // Skip Windows drive prefix "C:" / "C:\" so we never call CreateDirectoryW("C:").
    if path.len() >= 2 && is_ascii_alpha(path[0]) && path[1] == 58u8 {
        start = 3;
    }
    var at = start;
    while at <= path.len() {
        if at == path.len() || is_sep(path[at]) {
            if at > 0 && !is_sep(path[at - 1]) {
                let prefix = path[0..at]^;
                if !is_dir(prefix) {
                    let wprefix = io_wpath(prefix)!;
                    let view = wprefix.as_slice();
                    var ok: i32 = 0;
                    var err: u32 = 0u32;
                    trust {
                        ok = CreateDirectoryW(view[0]^, c_null());
                        if ok == 0 { err = GetLastError(); }
                    }
                    if ok == 0 {
                        // ERROR_ALREADY_EXISTS = 183
                        if !(err == 183u32 && is_dir(prefix)) { return .err(io.Error.Write); }
                    }
                }
            }
        }
        at += 1;
    }
    if !is_dir(path) { return .err(io.Error.Write); }
    return ();
}

// Removes an empty directory via Win32 RemoveDirectoryW.
pub fn remove_dir(path: [u8]^) -> ()!io.Error {
    let wpath = io_wpath(path)!;
    let view = wpath.as_slice();
    var ok: i32 = 0;
    trust { ok = RemoveDirectoryW(view[0]^); }
    if ok == 0 { return .err(io.Error.Write); }
    return ();
}

// Renames a file or directory, replacing an existing destination (MOVEFILE_REPLACE_EXISTING = 1).
pub fn rename(from: [u8]^, to: [u8]^) -> ()!io.Error {
    let wfrom = io_wpath(from)!;
    let wto = io_wpath(to)!;
    let from_view = wfrom.as_slice();
    let to_view = wto.as_slice();
    var ok: i32 = 0;
    trust { ok = MoveFileExW(from_view[0]^, to_view[0]^, 1u32); }
    if ok == 0 { return .err(io.Error.Write); }
    return ();
}

// Reads directory entry names as valid UTF-8 (skipping "." and "..") into an owned Vec<Vec<u8>>.
// The Win32 find handle is always closed by FindHandle's Drop on every exit path.
pub fn read_dir(path: [u8]^) -> Vec<Vec<u8>>!io.Error {
    let pattern = make_search_pattern(path)!;
    if !is_dir(path) { return .err(io.Error.Open); }
    var find_buf = alloc_find_buf()!;
    let raw_h = find_first_into(pattern.as_slice(), find_buf~);
    var entries: Vec<Vec<u8>> = Vec.new();
    if raw_h == -1 {
        var err: u32 = 0u32;
        trust { err = GetLastError(); }
        // ERROR_FILE_NOT_FOUND = 2, ERROR_NO_MORE_FILES = 18
        if err == 2u32 || err == 18u32 {
            return entries;
        }
        return .err(io.Error.Open);
    }
    let dir = FindHandle { h: raw_h };
    loop {
        extract_find_name(find_buf^)! match {
            Option.None() => {},
            Option.Some(item) => {
                push_entry_growing(entries~, item)!
            }
        };
        let has_next = find_next_into(dir.h, find_buf~);
        if has_next == 0 {
            var err: u32 = 0u32;
            trust { err = GetLastError(); }
            if err != 18u32 { return .err(io.Error.Read); }
            break;
        }
    }
    return entries;
}
