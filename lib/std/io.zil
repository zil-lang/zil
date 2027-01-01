// Linux x86_64 POSIX byte I/O. The foreign calls are synchronous, do not
// retain buffer addresses, reenter ZIL, or unwind. A File owns exactly one fd.
extern "C" fn read(fd: i32, buffer: [u8; 64]~&, count: i64) -> i64;
extern "C" fn write(fd: i32, buffer: [u8; 64]^&, count: i64) -> i64;
extern "C" fn dup(fd: i32) -> i32;
extern "C" fn close(fd: i32) -> i32;
extern "C" fn open(path: u8^&, flags: i32) -> i32;
extern "C" fn creat(path: u8^&, mode: i32) -> i32;
extern "C" fn zil_posix_openat_mode(dirfd: i32, path: u8^&, flags: i32, mode: u32) -> i32;
extern "C" fn zil_glibc_errno_exchange(next: i32) -> i32;

pub enum Error { Duplicate, Open, InvalidPath, Capacity, Allocation, Read, Write, NoProgress, InvalidResult, AlreadyExists, Unsupported, CloseAfterPublish, }
pub struct ReadResult { pub count: i64, pub eof: bool, }
pub struct File { fd: i32, }
impl Drop for File {
    fn drop(self: Self~) {
        if self.fd >= 0 {
            trust { close(self.fd); }
            self.fd = -1;
        }
    }
}
impl File {
    // Explicitly closes the file descriptor and surfaces OS close(2) errors (e.g. delayed flush EIO/ENOSPC).
    // Consumes File by value and disarms Drop to guarantee zero double-close and statically prevent use-after-close.
    pub fn close(self: Self) -> ()!Error {
        var owned = self;
        let fd = owned.fd;
        owned.fd = -1;
        if fd < 0 { return (); }
        var rc: i32 = 0;
        // On Linux POSIX, close(2) always releases the descriptor even on EINTR; never retry close.
        trust { rc = close(fd); }
        if rc != 0 { return .err(Error.Write); }
        return ();
    }
}

// The returned duplicate has independent ownership. Dropping it closes only
// that descriptor; the caller still owns the original fd.
pub fn duplicate(fd: i32) -> File!Error {
    var owned: i32 = -1;
    trust { owned = dup(fd); }
    if owned < 0 { return .err(Error.Duplicate); }
    return File { fd: owned };
}
pub fn stdin() -> File!Error { return duplicate(0); }
pub fn stdout() -> File!Error { return duplicate(1); }
pub fn stderr() -> File!Error { return duplicate(2); }

// Path bytes must be nonempty and contain no NUL. The private owned buffer
// supplies exactly one terminator and stays live throughout the C call.
fn c_path(path: [u8]^) -> Vec<u8>!Error {
    if path.len() == 0 || path.len() == 9223372036854775807 { return .err(Error.InvalidPath); }
    var at: i64 = 0;
    while at < path.len() {
        if path[at] == 0u8 { return .err(Error.InvalidPath); }
        at += 1;
    }
    var encoded: Vec<u8> = Vec.new();
    if !encoded.reserve(path.len() + 1) { return .err(Error.Allocation); }
    at = 0;
    while at < path.len() {
        encoded.try_push(path[at]) match {
            .ok(_) => {},
            .err(_) => { return .err(Error.InvalidResult); }
        };
        at += 1;
    }
    encoded.try_push(0u8) match {
        .ok(_) => {},
        .err(_) => { return .err(Error.InvalidResult); }
    };
    return encoded;
}

// open(O_RDONLY) and creat(mode) use the Linux x86_64 libc ABI.
pub fn open_read(path: [u8]^) -> File!Error {
    let name = c_path(path)!;
    let view = name.as_slice();
    var fd: i32 = -1;
    trust { fd = open(view[0]^, 0); }
    if fd < 0 { return .err(Error.Open); }
    return File { fd: fd };
}
pub fn create_write(path: [u8]^, mode: i32) -> File!Error {
    let name = c_path(path)!;
    let view = name.as_slice();
    var fd: i32 = -1;
    trust { fd = creat(view[0]^, mode); }
    if fd < 0 { return .err(Error.Open); }
    return File { fd: fd };
}

// Atomically creates a brand-new write-only file via openat(O_WRONLY|O_CREAT|O_EXCL|O_CLOEXEC).
// Fails with Error.AlreadyExists if path already exists (including symlinks and directories)
// without modifying or truncating any existing file.
pub fn create_new(path: [u8]^, mode: i32) -> File!Error {
    let name = c_path(path)!;
    let view = name.as_slice();
    if mode < 0 { return .err(Error.Open); }
    var fd: i32 = -1;
    var err: i32 = 0;
    // AT_FDCWD = -100; O_WRONLY(1) | O_CREAT(64) | O_EXCL(128) | O_CLOEXEC(524288) = 524481.
    loop {
        trust {
            zil_glibc_errno_exchange(0);
            fd = zil_posix_openat_mode(-100, view[0]^, 524481, u32(mode));
            if fd < 0 { err = zil_glibc_errno_exchange(0); }
        }
        if fd < 0 {
            // EINTR = 4 on Linux x86_64.
            if err == 4 { continue; }
            // EEXIST = 17 on Linux x86_64.
            if err == 17 { return .err(Error.AlreadyExists); }
            return .err(Error.Open);
        }
        break;
    }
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
// Interrupted calls (EINTR = 4 on Linux x86_64) are retried automatically.
// Bytes after count retain their old initialized values.
pub fn read_chunk(file: File^, buffer: [u8; 64]~) -> ReadResult!Error {
    var count: i64 = 0;
    loop {
        trust {
            zil_glibc_errno_exchange(0);
            count = read(file.fd, buffer, 64);
        }
        if count < 0 {
            var err: i32 = 0;
            trust { err = zil_glibc_errno_exchange(0); }
            if err == 4 { continue; }
            return .err(Error.Read);
        }
        break;
    }
    if count > 64 { return .err(Error.InvalidResult); }
    return ReadResult { count: count, eof: count == 0 };
}

// Read to EOF with an explicit byte limit. A capacity or I/O error drops the
// partial buffer; callers receive bytes only after a complete successful read.
// Errors preserve the current file cursor; retrying does not restart the read.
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

// Complete writes of arbitrary borrowed bytes to a raw fd using one fixed C ABI buffer.
// A short write is retried with the unwritten prefix; EINTR (4) is retried without
// losing progress; source is unchanged. On error, a prefix may already have reached the fd.
fn write_fd(fd: i32, source: [u8]^) -> ()!Error {
    var block = empty_buffer();
    var at: i64 = 0;
    while at < source.len() {
        var length = source.len() - at;
        if length > 64 { length = 64; }
        var copied: i64 = 0;
        while copied < length { block[copied] = source[at + copied]; copied += 1; }
        var remaining = length;
        while remaining > 0 {
            var written: i64 = 0;
            trust {
                zil_glibc_errno_exchange(0);
                written = write(fd, block^, remaining);
            }
            if written < 0 {
                var err: i32 = 0;
                trust { err = zil_glibc_errno_exchange(0); }
                if err == 4 { continue; }
                return .err(Error.Write);
            }
            if written == 0 { return .err(Error.NoProgress); }
            if written > remaining { return .err(Error.InvalidResult); }
            remaining -= written;
            var index: i64 = 0;
            while index < remaining { block[index] = block[index + written]; index += 1; }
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
        let digit: u8 = u8(48 - (rem));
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

// One POSIX write. The caller owns all 64 initialized bytes; only the requested
// prefix is exposed. Interrupted calls (EINTR = 4 on Linux x86_64) are retried;
// successful short progress is returned without retrying.
pub fn write_chunk(file: File^, buffer: [u8; 64]^, count: i64) -> i64!Error {
    if count < 0 || count > 64 { return .err(Error.Capacity); }
    if count == 0 { return i64(0); }
    var written: i64 = 0;
    loop {
        trust {
            zil_glibc_errno_exchange(0);
            written = write(file.fd, buffer, count);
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
    if written > count { return .err(Error.InvalidResult); }
    return written;
}
