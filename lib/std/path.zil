// Pure ZIL POSIX-style byte path manipulation helpers.
import std.io;

struct Segment { start: i64, end: i64, }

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
// An absolute child (starting with '/') replaces base; empty inputs return the other side.
pub fn join(base: [u8]^, child: [u8]^) -> Vec<u8>!io.Error {
    if child.len() > 0 && child[0] == 47u8 { return copy_bytes(child); }
    if base.len() == 0 { return copy_bytes(child); }
    if child.len() == 0 { return copy_bytes(base); }
    let need_sep = base[base.len() - 1] != 47u8;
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

// Returns the last non-empty path component after stripping trailing '/',
// or an empty slice for "/" or "".
pub fn file_name(path: [u8]^) -> [u8]^ {
    var end = path.len();
    while end > 0 && path[end - 1] == 47u8 { end -= 1; }
    if end == 0 { return path[0..0]^; }
    var start = end;
    while start > 0 && path[start - 1] != 47u8 { start -= 1; }
    return path[start..end]^;
}

// Returns the parent directory slice: "/" for "/foo", "" for "foo" or "/".
pub fn parent(path: [u8]^) -> [u8]^ {
    var end = path.len();
    while end > 0 && path[end - 1] == 47u8 { end -= 1; }
    if end == 0 { return path[0..0]^; }
    var cut = end;
    while cut > 0 && path[cut - 1] != 47u8 { cut -= 1; }
    if cut == 0 { return path[0..0]^; }
    var parent_end = cut;
    while parent_end > 1 && path[parent_end - 1] == 47u8 { parent_end -= 1; }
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

// Collapses repeated '/', resolves '.' segments, and resolves safe '..' segments
// (clamping at '/' for absolute paths and preserving leading '..' for relative paths).
pub fn normalize(path: [u8]^) -> Vec<u8>!io.Error {
    if path.len() == 0 {
        let empty: Vec<u8> = Vec.new();
        return empty;
    }
    let is_abs = path[0] == 47u8;
    var stack: Vec<Segment> = Vec.new();
    var at: i64 = 0;
    while at < path.len() {
        while at < path.len() && path[at] == 47u8 { at += 1; }
        if at >= path.len() { break; }
        let start = at;
        while at < path.len() && path[at] != 47u8 { at += 1; }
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
            } else if !is_abs {
                push_seg_growing(stack~, seg)!;
            }
        } else {
            push_seg_growing(stack~, seg)!;
        }
    }
    let count = stack.len();
    if count == 0 {
        var out: Vec<u8> = Vec.new();
        if !out.reserve(1) { return .err(io.Error.Allocation); }
        var ch: u8 = 46u8;
        if is_abs { ch = 47u8; }
        out.try_push(ch) match {
            .ok(_) => {},
            .err(_) => { return .err(io.Error.InvalidResult); }
        };
        return out;
    }
    var total: i64 = 0;
    if is_abs { total = 1; }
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
    if is_abs {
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
