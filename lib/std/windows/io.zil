// Windows x64 UCRT binary byte I/O with strict UTF-8 -> UTF-16LE path conversion.
// Every opened descriptor uses _wsopen_s(..., _O_BINARY, _SH_DENYNO, ...) and
// standard streams switch to _O_BINARY so LF bytes are preserved verbatim without
// CRLF text-mode translation. A File owns exactly one fd.
import std.utf8;

struct Win32Overlapped {
    internal: u64,
    internal_high: u64,
    offset_low: u32,
    offset_high: u32,
    h_event: c_handle,
}

extern "C" fn _read(fd: i32, buffer: u8~&, count: u32) -> i32;
extern "C" fn _write(fd: i32, buffer: [u8; 64]^&, count: u32) -> i32;
extern "C" fn _dup(fd: i32) -> i32;
extern "C" fn _close(fd: i32) -> i32;
extern "C" fn _setmode(fd: i32, mode: i32) -> i32;
extern "C" fn _get_osfhandle(fd: i32) -> i64;
extern "C" fn _wsopen_s(pfd: i32~&, path: u8^&, oflag: i32, shflag: i32, pmode: i32) -> i32;
extern "C" fn GetFileAttributesW(path: u8^&) -> u32;
extern "C" fn GetFileType(handle: c_handle) -> u32;
extern "C" fn GetFileSizeEx(handle: c_handle, file_size: i64~&) -> i32;
extern "C" fn ReadFile(handle: c_handle, buffer: u8~&, bytes_to_read: u32, bytes_read: u32~&, overlapped: Win32Overlapped~&) -> i32;
extern "C" fn GetLastError() -> u32;
extern "C" fn zil_glibc_errno_exchange(next: i32) -> i32;

pub enum Error { Duplicate, Open, InvalidPath, Capacity, Allocation, Read, Write, NoProgress, InvalidResult, AlreadyExists, Unsupported, CloseAfterPublish, }
pub struct ReadResult { pub count: i64, pub eof: bool, }
pub struct File { fd: i32, }
impl Drop for File {
    fn drop(self: Self~) {
        if self.fd >= 0 {
            trust { _close(self.fd); }
            self.fd = -1;
        }
    }
}
impl File {
    // Explicitly closes the UCRT descriptor and surfaces _close errors.
    // Consumes File by value and disarms Drop to guarantee zero double-close and statically prevent use-after-close.
    pub fn close(self: Self) -> ()!Error {
        var owned = self;
        let fd = owned.fd;
        owned.fd = -1;
        if fd < 0 { return (); }
        var rc: i32 = 0;
        trust { rc = _close(fd); }
        if rc != 0 { return .err(Error.Write); }
        return ();
    }
}

// The returned duplicate has independent ownership. Dropping it closes only
// that descriptor; the caller still owns the original fd.
pub fn duplicate(fd: i32) -> File!Error {
    var owned: i32 = -1;
    trust { owned = _dup(fd); }
    if owned < 0 { return .err(Error.Duplicate); }
    // _O_BINARY = 0x8000 (32768)
    trust { let _ = _setmode(owned, 32768); }
    return File { fd: owned };
}
pub fn stdin() -> File!Error { return duplicate(0); }
pub fn stdout() -> File!Error { return duplicate(1); }
pub fn stderr() -> File!Error { return duplicate(2); }

fn push_u16_le(buf: Vec<u8>~, unit: i32) -> ()!Error {
    buf.try_push(u8(unit % 256)) match {
        .ok(_) => {},
        .err(_) => { return .err(Error.InvalidResult); }
    };
    buf.try_push(u8(unit / 256)) match {
        .ok(_) => {},
        .err(_) => { return .err(Error.InvalidResult); }
    };
    return ();
}

// Encodes a non-empty NUL-free UTF-8 path to NUL-terminated UTF-16LE bytes.
// Vec<u8> allocates via malloc/HeapAlloc (16-byte aligned >= alignof(wchar_t)).
fn utf8_path_to_utf16(path: [u8]^) -> Vec<u8>!Error {
    if path.len() == 0 || path.len() > 4611686018427387900 { return .err(Error.InvalidPath); }
    var encoded: Vec<u8> = Vec.new();
    if !encoded.reserve((path.len() + 1) * 2) { return .err(Error.Allocation); }
    var at: i64 = 0;
    while at < path.len() {
        let s = utf8.decode(path, at);
        if s.status != 1 || s.value == 0 { return .err(Error.InvalidPath); }
        if s.value < 65536 {
            push_u16_le(encoded~, s.value)!;
        } else {
            let adj = s.value - 65536;
            push_u16_le(encoded~, 55296 + (adj / 1024))!;
            push_u16_le(encoded~, 56320 + (adj % 1024))!;
        }
        at = s.next;
    }
    push_u16_le(encoded~, 0)!;
    return encoded;
}

// Opens a UTF-8 path read-only in binary mode via UCRT _wsopen_s(_O_RDONLY|_O_BINARY, _SH_DENYNO).
pub fn open_read(path: [u8]^) -> File!Error {
    let wpath = utf8_path_to_utf16(path)!;
    let view = wpath.as_slice();
    var fd: i32 = -1;
    var rc: i32 = -1;
    // _O_RDONLY (0) | _O_BINARY (0x8000 = 32768), _SH_DENYNO = 0x40 (64)
    trust { rc = _wsopen_s(fd~, view[0]^, 32768, 64, 0); }
    if rc != 0 || fd < 0 { return .err(Error.Open); }
    return File { fd: fd };
}

// Creates or truncates a UTF-8 path write-only in binary mode via UCRT _wsopen_s.
pub fn create_write(path: [u8]^, _mode: i32) -> File!Error {
    let wpath = utf8_path_to_utf16(path)!;
    let view = wpath.as_slice();
    var fd: i32 = -1;
    var rc: i32 = -1;
    // _O_WRONLY (1) | _O_CREAT (0x0100) | _O_TRUNC (0x0200) | _O_BINARY (0x8000) = 33537
    // _SH_DENYNO = 0x40 (64), _S_IREAD (0x0100) | _S_IWRITE (0x0080) = 384
    trust { rc = _wsopen_s(fd~, view[0]^, 33537, 64, 384); }
    if rc != 0 || fd < 0 { return .err(Error.Open); }
    return File { fd: fd };
}

// Atomically creates a brand-new write-only binary file via UCRT _wsopen_s(_O_CREAT | _O_EXCL).
// Fails with Error.AlreadyExists if path already exists (including existing directories)
// without modifying or truncating any existing file.
pub fn create_new(path: [u8]^, mode: i32) -> File!Error {
    let wpath = utf8_path_to_utf16(path)!;
    let view = wpath.as_slice();
    if mode < 0 { return .err(Error.Open); }
    var fd: i32 = -1;
    var rc: i32 = -1;
    // _O_WRONLY (1) | _O_CREAT (0x0100) | _O_EXCL (0x0400) | _O_BINARY (0x8000) = 34049
    // _SH_DENYNO = 0x40 (64), _S_IREAD (0x0100) | _S_IWRITE (0x0080) = 384
    trust { rc = _wsopen_s(fd~, view[0]^, 34049, 64, 384); }
    // EEXIST = 17 on Windows UCRT.
    if rc == 17 { return .err(Error.AlreadyExists); }
    // EACCES = 13 can be returned by CreateFileW(CREATE_NEW) when path is an existing directory.
    if rc == 13 {
        var attrs: u32 = 4294967295u32;
        trust { attrs = GetFileAttributesW(view[0]^); }
        if attrs != 4294967295u32 && ((attrs / 16u32) % 2u32) != 0u32 {
            return .err(Error.AlreadyExists);
        }
    }
    if rc != 0 || fd < 0 { return .err(Error.Open); }
    return File { fd: fd };
}

pub fn empty_buffer() -> [u8; 64] {
    return [0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
            0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
            0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
            0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
            0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
            0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
            0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
            0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8];
}

fn win32_handle_from_fd(fd: i32) -> c_handle!Error {
    if fd < 0 { return .err(Error.Read); }
    var raw: i64 = -1;
    trust { raw = _get_osfhandle(fd); }
    if raw == -1 || raw == 0 { return .err(Error.Read); }
    trust { return (raw.^&.cast.<c_handle>()).*; }
}

// Reads up to buffer.len() bytes (capped at 1 GiB per syscall) from the current
// file offset into buffer. A short read is a successful count, zero is EOF, and
// negative return values map to Error.Read. Interrupted calls (EINTR = 4) are
// retried automatically. Bytes after count retain their old values.
pub fn read_into(file: File^, buffer: [u8]~) -> ReadResult!Error {
    if file.fd < 0 { return .err(Error.Read); }
    if buffer.len() == 0 { return ReadResult { count: 0, eof: false }; }
    var want = buffer.len();
    if want > 1073741824 { want = 1073741824; }
    var count: i32 = 0;
    loop {
        trust {
            zil_glibc_errno_exchange(0);
            count = _read(file.fd, buffer[0]~, u32(want));
        }
        if count < 0 {
            var err: i32 = 0;
            trust { err = zil_glibc_errno_exchange(0); }
            if err == 4 { continue; }
            return .err(Error.Read);
        }
        break;
    }
    let n = i64(count);
    if n > want { return .err(Error.InvalidResult); }
    return ReadResult { count: n, eof: n == 0 };
}

// A short read is a successful count, zero is EOF, and -1 is an I/O error.
// Interrupted calls (EINTR = 4) are retried automatically.
pub fn read_chunk(file: File^, buffer: [u8; 64]~) -> ReadResult!Error {
    return read_into(file, buffer[0..64]~);
}

// Reads up to buffer.len() bytes (capped at 1 GiB per syscall) starting at 64-bit
// byte offset via Win32 ReadFile with OVERLAPPED. Safe for concurrent read_at calls
// on a shared File^. Sequential cursor (read_into/read_chunk) preservation across
// read_at is platform-dependent (preserved on Linux pread; updated on Windows
// synchronous ReadFile with OVERLAPPED). Negative offsets return Error.Capacity;
// non-disk handles (pipes, consoles) return Error.Read. Bytes after count retain
// their old values.
pub fn read_at(file: File^, offset: i64, buffer: [u8]~) -> ReadResult!Error {
    if offset < 0 { return .err(Error.Capacity); }
    let h = win32_handle_from_fd(file.fd)!;
    // FILE_TYPE_DISK = 1 on Win32; reject pipes, consoles, and unknown handles consistently with POSIX ESPIPE.
    var ftype: u32 = 0u32;
    trust { ftype = GetFileType(h); }
    if ftype != 1u32 { return .err(Error.Read); }
    if buffer.len() == 0 { return ReadResult { count: 0, eof: false }; }
    var want = buffer.len();
    if want > 1073741824 { want = 1073741824; }
    let off_u64 = u64(offset);
    var ov = Win32Overlapped {
        internal: 0u64,
        internal_high: 0u64,
        offset_low: u32(off_u64 % 4294967296u64),
        offset_high: u32(off_u64 / 4294967296u64),
        h_event: c_null(),
    };
    var bytes_read: u32 = 0u32;
    var ok: i32 = 0;
    trust { ok = ReadFile(h, buffer[0]~, u32(want), bytes_read~, ov~); }
    if ok == 0 {
        var err: u32 = 0u32;
        trust { err = GetLastError(); }
        // ERROR_HANDLE_EOF = 38 on Win32.
        if err == 38u32 { return ReadResult { count: 0, eof: true }; }
        return .err(Error.Read);
    }
    let n = i64(bytes_read);
    if n > want { return .err(Error.InvalidResult); }
    return ReadResult { count: n, eof: n == 0 };
}

// Reads from 64-bit byte offset into buffer until buffer is completely filled or EOF
// is reached, returning total bytes read (< buffer.len() only on EOF). Retries short
// reads automatically. Safe for concurrent calls on a shared File^; sequential cursor
// preservation is platform-dependent.
pub fn read_at_full(file: File^, offset: i64, buffer: [u8]~) -> i64!Error {
    if offset < 0 { return .err(Error.Capacity); }
    if file.fd < 0 { return .err(Error.Read); }
    if buffer.len() == 0 {
        let _ = read_at(file, offset, buffer)!;
        return 0;
    }
    var done: i64 = 0;
    while done < buffer.len() {
        if offset > 9223372036854775807 - done { return .err(Error.Capacity); }
        let res = read_at(file, offset + done, buffer[done..buffer.len()]~)!;
        if res.eof || res.count == 0 { break; }
        done += res.count;
    }
    return done;
}

// Queries the current byte size of an open disk file handle via Win32 GetFileSizeEx.
// Returns Error.Read for closed descriptors or non-disk handles (pipes, consoles).
pub fn file_size(file: File^) -> i64!Error {
    let h = win32_handle_from_fd(file.fd)!;
    var ftype: u32 = 0u32;
    trust { ftype = GetFileType(h); }
    if ftype != 1u32 { return .err(Error.Read); }
    var sz: i64 = -1;
    var ok: i32 = 0;
    trust { ok = GetFileSizeEx(h, sz~); }
    if ok == 0 || sz < 0 { return .err(Error.Read); }
    return sz;
}

// Read to EOF with an explicit byte limit using a 64 KiB bulk read buffer.
pub fn read_to_end(file: File^, byte_limit: i64) -> Vec<u8>!Error {
    if byte_limit < 0 { return .err(Error.Capacity); }
    if file.fd < 0 { return .err(Error.Read); }
    var scratch_len: i64 = 65536;
    if byte_limit < 65535 { scratch_len = byte_limit + 1; }
    var scratch: Vec<u8> = Vec.new();
    if !scratch.reserve(scratch_len) { return .err(Error.Allocation); }
    var init_i: i64 = 0;
    while init_i < scratch_len {
        scratch.try_push(0u8) match {
            .ok(_) => {},
            .err(_) => { return .err(Error.InvalidResult); }
        };
        init_i += 1;
    }
    var data: Vec<u8> = Vec.new();
    let buf = scratch.as_mut_slice();
    loop {
        let length = data.len();
        let remaining = byte_limit - length;
        var want = scratch_len;
        if remaining < scratch_len { want = remaining + 1; }
        let result = read_into(file, buf[0..want]~)!;
        if result.eof { break; }
        if length > byte_limit - result.count { return .err(Error.Capacity); }
        let needed = length + result.count;
        let cap = data.capacity();
        if needed > cap {
            var next = cap;
            if next < 64 { next = 64; }
            while next < needed {
                if next > byte_limit / 2 { next = byte_limit; break; }
                next *= 2;
            }
            if next > byte_limit { next = byte_limit; }
            if !data.reserve(next) { return .err(Error.Allocation); }
        }
        var at: i64 = 0;
        while at < result.count {
            data.try_push(buf[at]) match {
                .ok(_) => {},
                .err(_) => { return .err(Error.InvalidResult); }
            };
            at += 1;
        }
    }
    return data;
}

fn write_fd(fd: i32, source: [u8]^) -> ()!Error {
    if fd == 1 || fd == 2 {
        // Ensure standard output/error preserve raw LF bytes on Windows.
        trust { let _ = _setmode(fd, 32768); }
    }
    var block = empty_buffer();
    var at: i64 = 0;
    while at < source.len() {
        var length = source.len() - at;
        if length > 64 { length = 64; }
        var copied: i64 = 0;
        while copied < length { block[copied] = source[at + copied]; copied += 1; }
        var remaining = length;
        while remaining > 0 {
            var written: i32 = 0;
            trust {
                zil_glibc_errno_exchange(0);
                written = _write(fd, block^, u32(remaining));
            }
            if written < 0 {
                var err: i32 = 0;
                trust { err = zil_glibc_errno_exchange(0); }
                if err == 4 { continue; }
                return .err(Error.Write);
            }
            if written == 0 { return .err(Error.NoProgress); }
            let w64 = i64(written);
            if w64 > remaining { return .err(Error.InvalidResult); }
            remaining -= w64;
            var index: i64 = 0;
            while index < remaining { block[index] = block[index + w64]; index += 1; }
        }
        at += length;
    }
    return ();
}

pub fn write_all(file: File^, source: [u8]^) -> ()!Error {
    return write_fd(file.fd, source);
}

pub fn print(bytes: [u8]^) -> ()!Error {
    return write_fd(1, bytes);
}

pub fn println(bytes: [u8]^) -> ()!Error {
    write_fd(1, bytes)!;
    return write_fd(1, "\n");
}

pub fn eprint(bytes: [u8]^) -> ()!Error {
    return write_fd(2, bytes);
}

pub fn eprintln(bytes: [u8]^) -> ()!Error {
    write_fd(2, bytes)!;
    return write_fd(2, "\n");
}

pub fn print_i64(value: i64) -> ()!Error {
    if value == 0 { return write_fd(1, "0"); }
    var buf = empty_buffer();
    var pos: i64 = 64;
    var cur = value;
    let neg = cur < 0;
    if !neg { cur = 0 - cur; }
    while cur < 0 {
        let rem = cur % 10;
        let digit: u8 = u8(48 - rem);
        pos -= 1;
        buf[pos] = digit;
        cur /= 10;
    }
    if neg {
        pos -= 1;
        buf[pos] = 45u8;
    }
    return write_fd(1, buf[pos..64]^);
}

pub fn println_i64(value: i64) -> ()!Error {
    print_i64(value)!;
    return write_fd(1, "\n");
}

pub fn write_chunk(file: File^, buffer: [u8; 64]^, count: i64) -> i64!Error {
    if count < 0 || count > 64 { return .err(Error.Capacity); }
    if count == 0 { return i64(0); }
    var written: i32 = 0;
    loop {
        trust {
            zil_glibc_errno_exchange(0);
            written = _write(file.fd, buffer, u32(count));
        }
        if written < 0 {
            var err: i32 = 0;
            trust { err = zil_glibc_errno_exchange(0); }
            if err == 4 { continue; }
            return .err(Error.Write);
        }
        break;
    }
    if written == 0 { return .err(Error.NoProgress); }
    let w64 = i64(written);
    if w64 > count { return .err(Error.InvalidResult); }
    return w64;
}
