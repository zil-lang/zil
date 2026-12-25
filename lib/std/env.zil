// Linux x86_64 POSIX process environment helpers.
import std.io;

extern "C" fn getenv(name: u8^&) -> c_handle;
extern "C" fn strlen(s: c_handle) -> usize;
extern "C" fn memcpy(dst: u8~&, src: c_handle, n: usize) -> c_handle;
extern "C" fn getcwd(buf: u8~&, size: usize) -> c_handle;
extern "C" fn _exit(code: i32);
extern "C" fn zil_glibc_errno_exchange(next: i32) -> i32;
extern "C" fn zil_process_arg_count() -> i64;
extern "C" fn zil_process_arg_ptr(index: i64) -> c_handle;

fn c_name(name: [u8]^) -> Vec<u8>!io.Error {
    if name.len() == 0 || name.len() == 9223372036854775807 { return .err(io.Error.InvalidPath); }
    var at: i64 = 0;
    while at < name.len() {
        if name[at] == 0u8 { return .err(io.Error.InvalidPath); }
        at += 1;
    }
    var encoded: Vec<u8> = Vec.new();
    if !encoded.reserve(name.len() + 1) { return .err(io.Error.Allocation); }
    at = 0;
    while at < name.len() {
        encoded.try_push(name[at]) match {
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
    unsafe { memcpy(dst[0]~, src, n); }
}

fn copy_from_c(dst: Vec<u8>~, src: c_handle, n: usize) {
    copy_slice_from_c(dst.as_mut_slice(), src, n);
}

fn copy_c_str(ptr: c_handle) -> Vec<u8>!io.Error {
    if ptr == c_null() { return .err(io.Error.InvalidResult); }
    var n: usize = 0usize;
    unsafe { n = strlen(ptr); }
    if u64(n) > 9223372036854775807u64 { return .err(io.Error.Capacity); }
    let length = i64(n);
    var out: Vec<u8> = Vec.new();
    if !out.reserve(length) { return .err(io.Error.Allocation); }
    var at: i64 = 0;
    while at < length {
        out.try_push(0u8) match {
            .ok(_) => {},
            .err(_) => { return .err(io.Error.InvalidResult); }
        };
        at += 1;
    }
    if length > 0 {
        copy_from_c(out~, ptr, n);
    }
    return out;
}

fn getcwd_slice(dst: [u8]~, size: usize) -> bool {
    var ptr = c_null();
    unsafe { ptr = getcwd(dst[0]~, size); }
    return ptr != c_null();
}

fn getcwd_into(dst: Vec<u8>~, size: usize) -> bool {
    return getcwd_slice(dst.as_mut_slice(), size);
}

// Looks up an environment variable by name, returning an owned Vec<u8> copy
// if present, or Option.None() if unset, empty name, or containing embedded NUL.
pub fn get(name: [u8]^) -> Option<Vec<u8>> {
    c_name(name) match {
        .err(_) => { return Option::<Vec<u8>>.None(); },
        .ok(encoded) => {
            let view = encoded.as_slice();
            var ptr = c_null();
            unsafe { ptr = getenv(view[0]^); }
            if ptr == c_null() { return Option::<Vec<u8>>.None(); }
            copy_c_str(ptr) match {
                .err(_) => { return Option::<Vec<u8>>.None(); },
                .ok(out) => { return Option::<Vec<u8>>.Some(out); }
            }
        }
    };
}

// Returns the number of process command-line arguments (argc, including argv[0]).
pub fn arg_count() -> i64 {
    var count: i64 = 0;
    unsafe { count = zil_process_arg_count(); }
    if count < 0 { return 0; }
    return count;
}

// Returns an owned Vec<u8> copy of argv[index] (without trailing NUL),
// or Option.None() if index is out of range, argv[index] is null, or allocation fails.
pub fn arg(index: i64) -> Option<Vec<u8>> {
    var ptr = c_null();
    unsafe { ptr = zil_process_arg_ptr(index); }
    if ptr == c_null() { return Option::<Vec<u8>>.None(); }
    copy_c_str(ptr) match {
        .err(_) => { return Option::<Vec<u8>>.None(); },
        .ok(out) => { return Option::<Vec<u8>>.Some(out); }
    };
}

// Collects all process command-line arguments (argv[0..argc]) into an owned Vec<Vec<u8>>.
pub fn args() -> Vec<Vec<u8>>!io.Error {
    let count = arg_count();
    var items: Vec<Vec<u8>> = Vec.new();
    if count > 0 {
        if !items.reserve(count) { return .err(io.Error.Allocation); }
    }
    var idx: i64 = 0;
    while idx < count {
        var ptr = c_null();
        unsafe { ptr = zil_process_arg_ptr(idx); }
        if ptr == c_null() { return .err(io.Error.InvalidResult); }
        let buf = copy_c_str(ptr)!;
        items.try_push(buf) match {
            .ok(_) => {},
            .err(_) => { return .err(io.Error.Allocation); }
        };
        idx += 1;
    }
    return items;
}

fn find_nul(view: [u8]^) -> i64 {
    var nul: i64 = 0;
    while nul < view.len() && view[nul] != 0u8 { nul += 1; }
    return nul;
}

// Returns the current working directory as an owned Vec<u8> (without NUL).
pub fn current_dir() -> Vec<u8>!io.Error {
    var size: i64 = 256;
    let max_size: i64 = 1048576;
    loop {
        var buf: Vec<u8> = Vec.new();
        if !buf.reserve(size) { return .err(io.Error.Allocation); }
        var at: i64 = 0;
        while at < size {
            buf.try_push(0u8) match {
                .ok(_) => {},
                .err(_) => { return .err(io.Error.InvalidResult); }
            };
            at += 1;
        }
        var err: i32 = 0;
        unsafe { zil_glibc_errno_exchange(0); }
        let ok = getcwd_into(buf~, usize(size));
        unsafe { err = zil_glibc_errno_exchange(0); }
        if ok {
            let nul = find_nul(buf.as_slice());
            buf.truncate(nul);
            return buf;
        }
        // ERANGE (34 on Linux x86_64): grow buffer and retry.
        if err == 34 && size <= max_size / 2 {
            size *= 2;
        } else {
            return .err(io.Error.Read);
        }
    }
}

// Terminates the current process immediately with the given exit code.
pub fn exit(code: i32) {
    unsafe { _exit(code); }
}
