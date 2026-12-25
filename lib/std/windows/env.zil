// Windows x64 Unicode process environment helpers via Win32 kernel32.dll (*W APIs).
// All public APIs accept and return strict UTF-8; UTF-8 <-> UTF-16LE conversion occurs
// uniformly at the Win32 system boundary (GetEnvironmentVariableW, GetCurrentDirectoryW,
// GetCommandLineW).
import std.io;
import std.utf8;

extern "C" fn GetEnvironmentVariableW(name: u8^&, buf: u8~&, size: u32) -> u32;
extern "C" fn GetCurrentDirectoryW(size: u32, buf: u8~&) -> u32;
extern "C" fn GetCommandLineW() -> c_handle;
extern "C" fn GetLastError() -> u32;
extern "C" fn wcslen(s: c_handle) -> usize;
extern "C" fn memcpy(dst: u8~&, src: c_handle, n: usize) -> c_handle;
extern "C" fn _exit(code: i32);

fn push_u16_le(buf: Vec<u8>~, unit: i32) -> ()!io.Error {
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

fn push_byte_growing(buf: Vec<u8>~, b: u8) -> ()!io.Error {
    let length = buf.len();
    let cap = buf.capacity();
    if length == cap {
        if cap > 4611686018427387903 { return .err(io.Error.Allocation); }
        var next: i64 = 16;
        if cap >= 16 { next = cap * 2; }
        if !buf.reserve(next) { return .err(io.Error.Allocation); }
    }
    buf.try_push(b) match {
        .ok(_) => { return (); },
        .err(_) => { return .err(io.Error.Allocation); }
    };
}

fn push_arg_growing(items: Vec<Vec<u8>>~, item: Vec<u8>) -> ()!io.Error {
    let length = items.len();
    let cap = items.capacity();
    if length == cap {
        if cap > 4611686018427387903 { return .err(io.Error.Allocation); }
        var next: i64 = 8;
        if cap >= 8 { next = cap * 2; }
        if !items.reserve(next) { return .err(io.Error.Allocation); }
    }
    items.try_push(item) match {
        .ok(_) => { return (); },
        .err(_) => { return .err(io.Error.Allocation); }
    };
}

fn utf8_to_utf16_nul(src: [u8]^) -> Vec<u8>!io.Error {
    if src.len() == 0 || src.len() > 4611686018427387900 { return .err(io.Error.InvalidPath); }
    var encoded: Vec<u8> = Vec.new();
    if !encoded.reserve((src.len() + 1) * 2) { return .err(io.Error.Allocation); }
    var at: i64 = 0;
    while at < src.len() {
        let s = utf8.decode(src, at);
        if s.status != 1 || s.value == 0 { return .err(io.Error.InvalidPath); }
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

fn read_u16_le(view: [u8]^, unit_idx: i64) -> i32 {
    let off = unit_idx * 2;
    return i32(view[off]) + i32(view[off + 1]) * 256;
}

fn utf16le_to_utf8(wbytes: [u8]^, units: i64) -> Vec<u8>!io.Error {
    if units < 0 || units * 2 > wbytes.len() { return .err(io.Error.InvalidResult); }
    var out: Vec<u8> = Vec.new();
    if units > 0 {
        if !out.reserve(units * 3) { return .err(io.Error.Allocation); }
    }
    var enc: [u8; 4] = [0u8, 0u8, 0u8, 0u8];
    var i: i64 = 0;
    while i < units {
        let u1 = read_u16_le(wbytes, i);
        var scalar: i32 = u1;
        if u1 >= 55296 && u1 <= 56319 {
            if i + 1 >= units { return .err(io.Error.InvalidResult); }
            let u2 = read_u16_le(wbytes, i + 1);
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
            out.try_push(enc[k]) match {
                .ok(_) => {},
                .err(_) => { return .err(io.Error.InvalidResult); }
            };
            k += 1;
        }
    }
    return out;
}

fn alloc_zero_bytes(n: i64) -> Vec<u8>!io.Error {
    var buf: Vec<u8> = Vec.new();
    if n > 0 {
        if !buf.reserve(n) { return .err(io.Error.Allocation); }
        var i: i64 = 0;
        while i < n {
            buf.try_push(0u8) match {
                .ok(_) => {},
                .err(_) => { return .err(io.Error.InvalidResult); }
            };
            i += 1;
        }
    }
    return buf;
}

fn query_env_into(wname: [u8]^, dst: Vec<u8>~, cap_units: u32) -> u32 {
    let view = dst.as_mut_slice();
    var written: u32 = 0u32;
    unsafe { written = GetEnvironmentVariableW(wname[0]^, view[0]~, cap_units); }
    return written;
}

fn get_env_utf8(name: [u8]^) -> Option<Vec<u8>>!io.Error {
    let wname = utf8_to_utf16_nul(name)!;
    let wname_view = wname.as_slice();
    var probe: [u8; 2] = [0u8, 0u8];
    var needed: u32 = 0u32;
    var err: u32 = 0u32;
    unsafe {
        needed = GetEnvironmentVariableW(wname_view[0]^, probe[0]~, 0u32);
        if needed == 0u32 { err = GetLastError(); }
    }
    if needed == 0u32 {
        // ERROR_ENVVAR_NOT_FOUND = 203
        if err == 203u32 { return Option::<Vec<u8>>.None(); }
        if err == 0u32 {
            let empty: Vec<u8> = Vec.new();
            return Option::<Vec<u8>>.Some(empty);
        }
        return .err(io.Error.Read);
    }
    var cap = needed;
    var attempts: i32 = 0;
    while attempts < 8 {
        let cap_bytes = i64(cap) * 2;
        var wbuf = alloc_zero_bytes(cap_bytes)!;
        let written = query_env_into(wname_view, wbuf~, cap);
        if written == 0u32 {
            var err2: u32 = 0u32;
            unsafe { err2 = GetLastError(); }
            if err2 == 203u32 { return Option::<Vec<u8>>.None(); }
            if err2 == 0u32 {
                let empty: Vec<u8> = Vec.new();
                return Option::<Vec<u8>>.Some(empty);
            }
            return .err(io.Error.Read);
        }
        if written < cap {
            let decoded = utf16le_to_utf8(wbuf.as_slice(), i64(written))!;
            return Option::<Vec<u8>>.Some(decoded);
        }
        cap = written;
        attempts += 1;
    }
    return .err(io.Error.Read);
}

// Looks up an environment variable by UTF-8 name via Win32 GetEnvironmentVariableW,
// returning an owned UTF-8 Vec<u8> copy if present, or Option.None() if unset,
// empty name, containing embedded NUL, or invalid UTF-8.
pub fn get(name: [u8]^) -> Option<Vec<u8>> {
    get_env_utf8(name) match {
        .err(_) => { return Option::<Vec<u8>>.None(); },
        .ok(opt) => { return opt; }
    };
}

fn query_cwd_into(dst: Vec<u8>~, cap_units: u32) -> u32 {
    let view = dst.as_mut_slice();
    var written: u32 = 0u32;
    unsafe { written = GetCurrentDirectoryW(cap_units, view[0]~); }
    return written;
}

// Returns the current working directory as a UTF-8 Vec<u8> via Win32 GetCurrentDirectoryW.
pub fn current_dir() -> Vec<u8>!io.Error {
    var probe: [u8; 2] = [0u8, 0u8];
    var needed: u32 = 0u32;
    unsafe { needed = GetCurrentDirectoryW(0u32, probe[0]~); }
    if needed == 0u32 { return .err(io.Error.Read); }
    var cap = needed;
    var attempts: i32 = 0;
    while attempts < 8 {
        var wbuf = alloc_zero_bytes(i64(cap) * 2)!;
        let written = query_cwd_into(wbuf~, cap);
        if written == 0u32 { return .err(io.Error.Read); }
        if written < cap {
            return utf16le_to_utf8(wbuf.as_slice(), i64(written));
        }
        cap = written;
        attempts += 1;
    }
    return .err(io.Error.Read);
}

fn copy_wide_from_c(dst: Vec<u8>~, src: c_handle, n_bytes: usize) {
    let view = dst.as_mut_slice();
    unsafe { memcpy(view[0]~, src, n_bytes); }
}

fn get_cmdline_utf8() -> Vec<u8>!io.Error {
    var ptr = c_null();
    unsafe { ptr = GetCommandLineW(); }
    if ptr == c_null() {
        let empty: Vec<u8> = Vec.new();
        return empty;
    }
    var units_u: usize = 0usize;
    unsafe { units_u = wcslen(ptr); }
    if u64(units_u) > 4611686018427387900u64 { return .err(io.Error.Capacity); }
    let units = i64(units_u);
    if units == 0 {
        let empty: Vec<u8> = Vec.new();
        return empty;
    }
    let byte_len = units * 2;
    var wbuf = alloc_zero_bytes(byte_len)!;
    copy_wide_from_c(wbuf~, ptr, usize(byte_len));
    return utf16le_to_utf8(wbuf.as_slice(), units);
}

fn is_cmd_ws(b: u8) -> bool {
    return b == 32u8 || b == 9u8;
}

// Parses a Windows UTF-8 command line (decoded losslessly from GetCommandLineW)
// using Microsoft's documented CommandLineToArgvW / MSVC CRT argv parsing rules.
fn parse_win32_cmdline(cmd: [u8]^) -> Vec<Vec<u8>>!io.Error {
    var items: Vec<Vec<u8>> = Vec.new();
    var at: i64 = 0;
    while at < cmd.len() && is_cmd_ws(cmd[at]) { at += 1; }
    if at >= cmd.len() { return items; }

    // 1. argv[0]: quoted string (no backslash escaping) or unquoted token up to space/tab.
    var arg0: Vec<u8> = Vec.new();
    if cmd[at] == 34u8 {
        at += 1;
        while at < cmd.len() && cmd[at] != 34u8 {
            push_byte_growing(arg0~, cmd[at])!;
            at += 1;
        }
        if at < cmd.len() && cmd[at] == 34u8 { at += 1; }
    } else {
        while at < cmd.len() && !is_cmd_ws(cmd[at]) {
            push_byte_growing(arg0~, cmd[at])!;
            at += 1;
        }
    }
    push_arg_growing(items~, arg0)!;

    // 2. argv[1..]: standard Win32 backslash-before-quote + quote-toggle + "" rules.
    while at < cmd.len() {
        while at < cmd.len() && is_cmd_ws(cmd[at]) { at += 1; }
        if at >= cmd.len() { break; }

        var cur: Vec<u8> = Vec.new();
        var in_quotes = false;
        while at < cmd.len() {
            if !in_quotes && is_cmd_ws(cmd[at]) { break; }
            var bs: i64 = 0;
            while at < cmd.len() && cmd[at] == 92u8 {
                bs += 1;
                at += 1;
            }
            if at < cmd.len() && cmd[at] == 34u8 {
                var half: i64 = 0;
                while half < bs / 2 {
                    push_byte_growing(cur~, 92u8)!;
                    half += 1;
                }
                if bs % 2 == 1 {
                    push_byte_growing(cur~, 34u8)!;
                    at += 1;
                } else {
                    if in_quotes && at + 1 < cmd.len() && cmd[at + 1] == 34u8 {
                        push_byte_growing(cur~, 34u8)!;
                        at += 2;
                    } else {
                        in_quotes = !in_quotes;
                        at += 1;
                    }
                }
            } else {
                var k: i64 = 0;
                while k < bs {
                    push_byte_growing(cur~, 92u8)!;
                    k += 1;
                }
                if at < cmd.len() && (in_quotes || !is_cmd_ws(cmd[at])) {
                    push_byte_growing(cur~, cmd[at])!;
                    at += 1;
                }
            }
        }
        push_arg_growing(items~, cur)!;
    }
    return items;
}

// Collects all process command-line arguments (argv[0..argc]) as lossless UTF-8
// decoded from Win32 GetCommandLineW().
pub fn args() -> Vec<Vec<u8>>!io.Error {
    let cmd = get_cmdline_utf8()!;
    return parse_win32_cmdline(cmd.as_slice());
}

// Returns the number of process command-line arguments (argc, including argv[0]).
pub fn arg_count() -> i64 {
    args() match {
        .err(_) => { return 0; },
        .ok(items) => { return items.len(); }
    };
}

// Returns an owned UTF-8 Vec<u8> copy of argv[index], or Option.None() if out of range.
pub fn arg(index: i64) -> Option<Vec<u8>> {
    if index < 0 { return Option::<Vec<u8>>.None(); }
    args() match {
        .err(_) => { return Option::<Vec<u8>>.None(); },
        .ok(items) => {
            if index >= items.len() { return Option::<Vec<u8>>.None(); }
            let src = items.at(index).as_slice();
            var out: Vec<u8> = Vec.new();
            if src.len() > 0 {
                if !out.reserve(src.len()) { return Option::<Vec<u8>>.None(); }
                var i: i64 = 0;
                while i < src.len() {
                    out.try_push(src[i]) match {
                        .ok(_) => {},
                        .err(_) => { return Option::<Vec<u8>>.None(); }
                    };
                    i += 1;
                }
            }
            return Option::<Vec<u8>>.Some(out);
        }
    };
}

// Terminates the current process immediately with the given exit code.
pub fn exit(code: i32) {
    unsafe { _exit(code); }
}
