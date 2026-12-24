// Windows-aware byte path manipulation helpers.
// Accepts both '/' and '\' separators as well as drive prefixes (C:\, C:/)
// and UNC prefixes (\\server\share), while emitting '/' separators on join/normalize
// (universally accepted by Win32/UCRT APIs and matching cross-platform path output).
import std.io;

struct Segment { start: i64, end: i64, }

fn is_sep(b: u8) -> bool {
    return b == 47u8 || b == 92u8;
}

fn is_ascii_alpha(b: u8) -> bool {
    return (b >= 65u8 && b <= 90u8) || (b >= 97u8 && b <= 122u8);
}

fn has_drive_prefix(path: [u8]^) -> bool {
    return path.len() >= 2 && is_ascii_alpha(path[0]) && path[1] == 58u8;
}

fn is_unc_prefix(path: [u8]^) -> bool {
    return path.len() >= 3 && is_sep(path[0]) && is_sep(path[1]) && !is_sep(path[2]);
}

fn is_absolute(path: [u8]^) -> bool {
    if path.len() == 0 { return false; }
    if is_sep(path[0]) { return true; }
    if has_drive_prefix(path) { return true; }
    return false;
}

fn copy_bytes(src: [u8]^) -> Vec<u8>!io.Error {
    var out: Vec<u8> = Vec.new();
    if !out.reserve(src.len()) { return .err(io.Error.Allocation); }
    var at: i64 = 0;
    while at < src.len() {
        out.try_push(src[at]) match {
            .ok(_) => {},
            .err(_) => { return .err(io.Error.InvalidResult); }
        };
        at += 1;
    }
    return out;
}

fn push_seg_growing(stack: Vec<Segment>~, seg: Segment) -> ()!io.Error {
    let length = stack.len();
    let cap = stack.capacity();
    if length == cap {
        if cap > 4611686018427387903 { return .err(io.Error.Allocation); }
        var next: i64 = 8;
        if cap >= 8 { next = cap * 2; }
        if !stack.reserve(next) { return .err(io.Error.Allocation); }
    }
    stack.try_push(seg) match {
        .ok(_) => { return (); },
        .err(_) => { return .err(io.Error.Allocation); }
    };
}

fn seg_is_dotdot(path: [u8]^, seg: Segment) -> bool {
    return seg.end - seg.start == 2 && path[seg.start] == 46u8 && path[seg.start + 1] == 46u8;
}

// Joins base and child with a single '/' separator.
// An absolute child replaces base; empty inputs return the other side.
pub fn join(base: [u8]^, child: [u8]^) -> Vec<u8>!io.Error {
    if is_absolute(child) { return copy_bytes(child); }
    if base.len() == 0 { return copy_bytes(child); }
    if child.len() == 0 { return copy_bytes(base); }
    let last = base[base.len() - 1];
    let need_sep = !is_sep(last) && !(base.len() == 2 && has_drive_prefix(base));
    var sep_len: i64 = 0;
    if need_sep { sep_len = 1; }
    if base.len() > 9223372036854775807 - sep_len { return .err(io.Error.Capacity); }
    let prefix_len = base.len() + sep_len;
    if prefix_len > 9223372036854775807 - child.len() { return .err(io.Error.Capacity); }
    let total = prefix_len + child.len();
    var out: Vec<u8> = Vec.new();
    if !out.reserve(total) { return .err(io.Error.Allocation); }
    var at: i64 = 0;
    while at < base.len() {
        out.try_push(base[at]) match {
            .ok(_) => {},
            .err(_) => { return .err(io.Error.InvalidResult); }
        };
        at += 1;
    }
    if need_sep {
        out.try_push(47u8) match {
            .ok(_) => {},
            .err(_) => { return .err(io.Error.InvalidResult); }
        };
    }
    at = 0;
    while at < child.len() {
        out.try_push(child[at]) match {
            .ok(_) => {},
            .err(_) => { return .err(io.Error.InvalidResult); }
        };
        at += 1;
    }
    return out;
}

// Returns the last non-empty path component after stripping trailing '/' and '\',
// or an empty slice for "/", "\", "C:\", "C:", or "".
pub fn file_name(path: [u8]^) -> [u8]^ {
    var min_start: i64 = 0;
    if has_drive_prefix(path) { min_start = 2; }
    var end = path.len();
    while end > min_start && is_sep(path[end - 1]) { end -= 1; }
    if end <= min_start { return path[0..0]^; }
    var start = end;
    while start > min_start && !is_sep(path[start - 1]) { start -= 1; }
    return path[start..end]^;
}

// Returns the parent directory slice: "/" for "/foo", "C:\" for "C:\foo", "" for "foo", "/", or "C:\".
pub fn parent(path: [u8]^) -> [u8]^ {
    var min_start: i64 = 0;
    if has_drive_prefix(path) { min_start = 2; }
    var end = path.len();
    while end > min_start && is_sep(path[end - 1]) { end -= 1; }
    if end <= min_start { return path[0..0]^; }
    var cut = end;
    while cut > min_start && !is_sep(path[cut - 1]) { cut -= 1; }
    if cut <= min_start {
        if min_start > 0 {
            return path[0..min_start]^;
        }
        return path[0..0]^;
    }
    var parent_end = cut;
    while parent_end > min_start + 1 && is_sep(path[parent_end - 1]) { parent_end -= 1; }
    return path[0..parent_end]^;
}

// Returns the extension after the last '.' in file_name, excluding leading dot files
// such as ".gitignore".
pub fn extension(path: [u8]^) -> [u8]^ {
    let name = file_name(path);
    if name.len() <= 1 { return name[0..0]^; }
    var at = name.len() - 1;
    while at > 0 {
        if name[at] == 46u8 {
            return name[at + 1..name.len()]^;
        }
        at -= 1;
    }
    return name[0..0]^;
}

// Collapses repeated '/' and '\', resolves '.' segments, and resolves safe '..'
// segments (clamping at root/drive-root for absolute paths and preserving leading '..'
// for relative paths).
pub fn normalize(path: [u8]^) -> Vec<u8>!io.Error {
    if path.len() == 0 {
        let empty: Vec<u8> = Vec.new();
        return empty;
    }
    let has_drive = has_drive_prefix(path);
    let is_unc = !has_drive && is_unc_prefix(path);
    var root_abs = false;
    var at: i64 = 0;
    if has_drive {
        at = 2;
        if at < path.len() && is_sep(path[at]) {
            root_abs = true;
        }
    } else if is_unc {
        root_abs = true;
        at = 2;
    } else if is_sep(path[0]) {
        root_abs = true;
    }

    var stack: Vec<Segment> = Vec.new();
    while at < path.len() {
        while at < path.len() && is_sep(path[at]) { at += 1; }
        if at >= path.len() { break; }
        let start = at;
        while at < path.len() && !is_sep(path[at]) { at += 1; }
        let seg = Segment { start: start, end: at };
        let seg_len = at - start;
        if seg_len == 1 && path[start] == 46u8 {
            // Skip "." segment.
        } else if seg_len == 2 && path[start] == 46u8 && path[start + 1] == 46u8 {
            let depth = stack.len();
            if depth > 0 {
                let top = stack.at(depth - 1).*;
                if seg_is_dotdot(path, top) {
                    push_seg_growing(stack~, seg)!;
                } else {
                    let _ = stack.pop();
                }
            } else if !root_abs {
                push_seg_growing(stack~, seg)!;
            }
        } else {
            push_seg_growing(stack~, seg)!;
        }
    }

    let count = stack.len();
    if count == 0 {
        var out: Vec<u8> = Vec.new();
        if has_drive {
            var cap: i64 = 2;
            if root_abs { cap = 3; }
            if !out.reserve(cap) { return .err(io.Error.Allocation); }
            out.try_push(path[0]) match {
                .ok(_) => {},
                .err(_) => { return .err(io.Error.InvalidResult); }
            };
            out.try_push(58u8) match {
                .ok(_) => {},
                .err(_) => { return .err(io.Error.InvalidResult); }
            };
            if root_abs {
                out.try_push(47u8) match {
                    .ok(_) => {},
                    .err(_) => { return .err(io.Error.InvalidResult); }
                };
            }
            return out;
        }
        if is_unc {
            if !out.reserve(2) { return .err(io.Error.Allocation); }
            out.try_push(92u8) match {
                .ok(_) => {},
                .err(_) => { return .err(io.Error.InvalidResult); }
            };
            out.try_push(92u8) match {
                .ok(_) => {},
                .err(_) => { return .err(io.Error.InvalidResult); }
            };
            return out;
        }
        if !out.reserve(1) { return .err(io.Error.Allocation); }
        var ch: u8 = 46u8;
        if root_abs { ch = 47u8; }
        out.try_push(ch) match {
            .ok(_) => {},
            .err(_) => { return .err(io.Error.InvalidResult); }
        };
        return out;
    }

    var total: i64 = 0;
    if has_drive {
        total += 2;
        if root_abs { total += 1; }
    } else if is_unc {
        total += 2;
    } else if root_abs {
        total += 1;
    }
    var idx: i64 = 0;
    while idx < count {
        if idx > 0 {
            if total == 9223372036854775807 { return .err(io.Error.Capacity); }
            total += 1;
        }
        let seg = stack.at(idx).*;
        let len = seg.end - seg.start;
        if total > 9223372036854775807 - len { return .err(io.Error.Capacity); }
        total += len;
        idx += 1;
    }

    var out: Vec<u8> = Vec.new();
    if !out.reserve(total) { return .err(io.Error.Allocation); }
    if has_drive {
        out.try_push(path[0]) match {
            .ok(_) => {},
            .err(_) => { return .err(io.Error.InvalidResult); }
        };
        out.try_push(58u8) match {
            .ok(_) => {},
            .err(_) => { return .err(io.Error.InvalidResult); }
        };
        if root_abs {
            out.try_push(47u8) match {
                .ok(_) => {},
                .err(_) => { return .err(io.Error.InvalidResult); }
            };
        }
    } else if is_unc {
        out.try_push(92u8) match {
            .ok(_) => {},
            .err(_) => { return .err(io.Error.InvalidResult); }
        };
        out.try_push(92u8) match {
            .ok(_) => {},
            .err(_) => { return .err(io.Error.InvalidResult); }
        };
    } else if root_abs {
        out.try_push(47u8) match {
            .ok(_) => {},
            .err(_) => { return .err(io.Error.InvalidResult); }
        };
    }
    idx = 0;
    while idx < count {
        if idx > 0 {
            out.try_push(47u8) match {
                .ok(_) => {},
                .err(_) => { return .err(io.Error.InvalidResult); }
            };
        }
        let seg = stack.at(idx).*;
        var pos = seg.start;
        while pos < seg.end {
            out.try_push(path[pos]) match {
                .ok(_) => {},
                .err(_) => { return .err(io.Error.InvalidResult); }
            };
            pos += 1;
        }
        idx += 1;
    }
    return out;
}
