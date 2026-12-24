// Windows x64 UCRT binary byte I/O with strict UTF-8 -> UTF-16LE path conversion.
// Every opened descriptor uses _wsopen_s(..., _O_BINARY, _SH_DENYNO, ...) and
// standard streams switch to _O_BINARY so LF bytes are preserved verbatim without
// CRLF text-mode translation. A File owns exactly one fd.
import std.utf8;

extern "C" fn _read(fd: i32, buffer: [u8; 64]~&, count: u32) -> i32;
extern "C" fn _write(fd: i32, buffer: [u8; 64]^&, count: u32) -> i32;
extern "C" fn _dup(fd: i32) -> i32;
extern "C" fn _close(fd: i32) -> i32;
extern "C" fn _setmode(fd: i32, mode: i32) -> i32;
extern "C" fn _wsopen_s(pfd: i32~&, path: u8^&, oflag: i32, shflag: i32, pmode: i32) -> i32;
extern "C" fn zil_glibc_errno_exchange(next: i32) -> i32;

pub enum Error { Duplicate, Open, InvalidPath, Capacity, Allocation, Read, Write, NoProgress, InvalidResult, }
pub struct ReadResult { pub count: i64, pub eof: bool, }
pub struct File { fd: i32, }
impl Drop for File { fn drop(self: Self~) { unsafe { _close(self.fd); } } }

// The returned duplicate has independent ownership. Dropping it closes only
// that descriptor; the caller still owns the original fd.
pub fn duplicate(fd: i32) -> File!Error {
    var owned: i32 = -1;
    unsafe { owned = _dup(fd); }
    if owned < 0 { return .err(Error.Duplicate); }
    // _O_BINARY = 0x8000 (32768)
    unsafe { let _ = _setmode(owned, 32768); }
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
    unsafe { rc = _wsopen_s(fd~, view[0]^, 32768, 64, 0); }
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
    unsafe { rc = _wsopen_s(fd~, view[0]^, 33537, 64, 384); }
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

// A short read is a successful count, zero is EOF, and -1 is an I/O error.
// Interrupted calls (EINTR = 4) are retried automatically.
pub fn read_chunk(file: File^, buffer: [u8; 64]~) -> ReadResult!Error {
    var count: i32 = 0;
    loop {
        unsafe {
            zil_glibc_errno_exchange(0);
            count = _read(file.fd, buffer, 64u32);
        }
        if count < 0 {
            var err: i32 = 0;
            unsafe { err = zil_glibc_errno_exchange(0); }
            if err == 4 { continue; }
            return .err(Error.Read);
        }
        break;
    }
    if count > 64 { return .err(Error.InvalidResult); }
    return ReadResult { count: i64(count), eof: count == 0 };
}

// Read to EOF with an explicit byte limit.
pub fn read_to_end(file: File^, byte_limit: i64) -> Vec<u8>!Error {
    if byte_limit < 0 { return .err(Error.Capacity); }
    var data: Vec<u8> = Vec.new();
    var block = empty_buffer();
    loop {
        let result = read_chunk(file, block~)!;
        if result.eof { break; }
        let length = data.len();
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
            data.try_push(block[at]) match {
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
        unsafe { let _ = _setmode(fd, 32768); }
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
            unsafe {
                zil_glibc_errno_exchange(0);
                written = _write(fd, block^, u32(remaining));
            }
            if written < 0 {
                var err: i32 = 0;
                unsafe { err = zil_glibc_errno_exchange(0); }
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
        unsafe {
            zil_glibc_errno_exchange(0);
            written = _write(file.fd, buffer, u32(count));
        }
        if written < 0 {
            var err: i32 = 0;
            unsafe { err = zil_glibc_errno_exchange(0); }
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
