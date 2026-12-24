// Persistent atomic file storage for CLI Todo items.
import std.fs;
import std.int;
import std.path;
import std.string;

pub enum TodoError {
    BadArgs,
    InvalidId,
    NotFound,
    EmptyTitle,
    CorruptStore,
    InvalidUtf8,
    Allocation,
    Io,
}

pub struct TodoItem {
    pub id: i64,
    pub done: bool,
    pub title: string.String,
}

pub struct TodoList {
    pub next_id: i64,
    items: Vec<TodoItem>,
}

pub fn bytes_eq(a: [u8]^, b: [u8]^) -> bool {
    if a.len() != b.len() {
        return false;
    }
    var at: i64 = 0;
    while at < a.len() {
        if a[at] != b[at] {
            return false;
        }
        at += 1;
    }
    return true;
}

fn push_byte(buf: Vec<u8>~, byte: u8) -> ()!TodoError {
    let cur = buf.len();
    if cur >= buf.capacity() {
        var next: i64 = 32;
        if cur >= 32 {
            if cur > 4611686018427387903 {
                return .err(TodoError.Allocation);
            }
            next = cur * 2;
        }
        if !buf.reserve(next) {
            return .err(TodoError.Allocation);
        }
    }
    buf.try_push(byte) match {
        .ok(()) => { return (); },
        .err(_) => { return .err(TodoError.Allocation); }
    };
}

fn push_slice(buf: Vec<u8>~, slice: [u8]^) -> ()!TodoError {
    var at: i64 = 0;
    while at < slice.len() {
        push_byte(buf, slice[at])!;
        at += 1;
    }
    return ();
}

pub fn push_item(items: Vec<TodoItem>~, item: TodoItem) -> ()!TodoError {
    let cur = items.len();
    if cur >= items.capacity() {
        var next: i64 = 8;
        if cur >= 8 {
            if cur > 4611686018427387903 {
                return .err(TodoError.Allocation);
            }
            next = cur * 2;
        }
        if !items.reserve(next) {
            return .err(TodoError.Allocation);
        }
    }
    items.try_push(item) match {
        .ok(()) => { return (); },
        .err(_) => { return .err(TodoError.Allocation); }
    };
}

pub fn item_count(list: TodoList^) -> i64 {
    return list.items.len();
}

pub fn item_at(list: TodoList^, index: i64) -> TodoItem^ {
    return list.items.at(index);
}

pub fn append_item(list: TodoList~, title: string.String) -> i64!TodoError {
    let assigned_id = list.next_id;
    list.next_id += 1;
    let item = TodoItem {
        id: assigned_id,
        done: false,
        title: title,
    };
    push_item(list.items~, item)!;
    return assigned_id;
}

pub fn mark_item_done(list: TodoList~, target_id: i64) -> ()!TodoError {
    if target_id <= 0 {
        return .err(TodoError.InvalidId);
    }
    var idx: i64 = 0;
    let count = list.items.len();
    while idx < count {
        let item = list.items.at_mut(idx);
        if item.id == target_id {
            item.done = true;
            return ();
        }
        idx += 1;
    }
    return .err(TodoError.NotFound);
}

pub fn remove_item_by_id(list: TodoList~, target_id: i64) -> ()!TodoError {
    if target_id <= 0 {
        return .err(TodoError.InvalidId);
    }
    var found: i64 = -1;
    var idx: i64 = 0;
    let count = list.items.len();
    while idx < count {
        let item = list.items.at(idx);
        if item.id == target_id {
            found = idx;
            break;
        }
        idx += 1;
    }
    if found < 0 {
        return .err(TodoError.NotFound);
    }
    let tail_len = count - 1 - found;
    var tail: Vec<TodoItem> = Vec.new();
    if tail_len > 0 && !tail.reserve(tail_len) {
        return .err(TodoError.Allocation);
    }
    var move_idx: i64 = 0;
    while move_idx < tail_len {
        list.items.pop() match {
            Option.Some(moved) => {
                tail.try_push(moved) match {
                    .ok(()) => {},
                    .err(_) => { return .err(TodoError.Allocation); }
                }
            },
            Option.None() => { return .err(TodoError.CorruptStore); }
        };
        move_idx += 1;
    }
    let _removed = list.items.pop();
    while tail.len() > 0 {
        tail.pop() match {
            Option.Some(restored) => {
                list.items.try_push(restored) match {
                    .ok(()) => {},
                    .err(_) => { return .err(TodoError.Allocation); }
                }
            },
            Option.None() => {}
        };
    }
    return ();
}

fn parse_store_i64(raw: [u8]^) -> i64!TodoError {
    int.parse_i64(raw) match {
        .ok(n) => { return n; },
        .err(_) => { return .err(TodoError.CorruptStore); }
    };
}

fn read_store_bytes(store_path: [u8]^) -> Vec<u8>!TodoError {
    fs.read_to_bytes(store_path) match {
        .ok(b) => { return b; },
        .err(_) => { return .err(TodoError.Io); }
    };
}

fn decode_store_utf8(raw: [u8]^, byte_limit: i64) -> string.String!TodoError {
    string.from_utf8(raw, byte_limit) match {
        .ok(s) => { return s; },
        .err(_) => { return .err(TodoError.CorruptStore); }
    };
}

fn split_store_lines(text: string.String^, byte_limit: i64) -> Vec<string.String>!TodoError {
    string.lines(text, byte_limit) match {
        .ok(ls) => { return ls; },
        .err(_) => { return .err(TodoError.Allocation); }
    };
}

fn escape_title(out: Vec<u8>~, raw: [u8]^) -> ()!TodoError {
    var at: i64 = 0;
    while at < raw.len() {
        let ch = raw[at];
        if ch == 92u8 {
            push_slice(out, "\\\\")!;
        } else if ch == 9u8 {
            push_slice(out, "\\t")!;
        } else if ch == 10u8 {
            push_slice(out, "\\n")!;
        } else if ch == 13u8 {
            push_slice(out, "\\r")!;
        } else {
            push_byte(out, ch)!;
        }
        at += 1;
    }
    return ();
}

fn unescape_title(raw: [u8]^, byte_limit: i64) -> string.String!TodoError {
    var out: Vec<u8> = Vec.new();
    var at: i64 = 0;
    while at < raw.len() {
        let ch = raw[at];
        if ch == 92u8 {
            if at + 1 >= raw.len() {
                return .err(TodoError.CorruptStore);
            }
            let esc = raw[at + 1];
            if esc == 92u8 {
                push_byte(out~, 92u8)!;
            } else if esc == 116u8 {
                push_byte(out~, 9u8)!;
            } else if esc == 110u8 {
                push_byte(out~, 10u8)!;
            } else if esc == 114u8 {
                push_byte(out~, 13u8)!;
            } else {
                return .err(TodoError.CorruptStore);
            }
            at += 2;
        } else {
            push_byte(out~, ch)!;
            at += 1;
        }
    }
    string.from_utf8(out.as_slice(), byte_limit) match {
        .ok(s) => { return s; },
        .err(_) => { return .err(TodoError.InvalidUtf8); }
    };
}

fn parse_item_line(line: [u8]^, byte_limit: i64) -> TodoItem!TodoError {
    var first_tab: i64 = -1;
    var second_tab: i64 = -1;
    var at: i64 = 0;
    while at < line.len() {
        if line[at] == 9u8 {
            if first_tab < 0 {
                first_tab = at;
            } else {
                second_tab = at;
                break;
            }
        }
        at += 1;
    }
    if first_tab <= 0 || second_tab <= first_tab + 1 {
        return .err(TodoError.CorruptStore);
    }
    let id = parse_store_i64(line[0..first_tab]^)!;
    if id <= 0 {
        return .err(TodoError.CorruptStore);
    }
    let done_slice = line[first_tab + 1..second_tab]^;
    var done = false;
    if bytes_eq(done_slice, "1") {
        done = true;
    } else if bytes_eq(done_slice, "0") {
        done = false;
    } else {
        return .err(TodoError.CorruptStore);
    }
    let title = unescape_title(line[second_tab + 1..line.len()]^, byte_limit)!;
    return TodoItem {
        id: id,
        done: done,
        title: title,
    };
}

pub fn load(store_path: [u8]^, byte_limit: i64) -> TodoList!TodoError {
    if !fs.exists(store_path) {
        return TodoList {
            next_id: 1,
            items: Vec.new(),
        };
    }
    let raw = read_store_bytes(store_path)!;
    let text = decode_store_utf8(raw.as_slice(), byte_limit)!;
    let split_lines = split_store_lines(text^, byte_limit)!;
    let line_count = split_lines.len();
    if line_count == 0 {
        return TodoList {
            next_id: 1,
            items: Vec.new(),
        };
    }
    let header_line = string.as_bytes(split_lines.at(0));
    if header_line.len() < 6 || !bytes_eq(header_line[0..5]^, "NEXT ") {
        return .err(TodoError.CorruptStore);
    }
    let next_id = parse_store_i64(header_line[5..header_line.len()]^)!;
    if next_id < 1 {
        return .err(TodoError.CorruptStore);
    }
    var items: Vec<TodoItem> = Vec.new();
    var idx: i64 = 1;
    while idx < line_count {
        let line_bytes = string.as_bytes(split_lines.at(idx));
        if line_bytes.len() > 0 {
            let item = parse_item_line(line_bytes, byte_limit)!;
            push_item(items~, item)!;
        }
        idx += 1;
    }
    return TodoList {
        next_id: next_id,
        items: items,
    };
}

fn serialize_list(list: TodoList^) -> Vec<u8>!TodoError {
    var out: Vec<u8> = Vec.new();
    push_slice(out~, "NEXT ")!;
    let next_dec = int.format_i64(list.next_id);
    push_slice(out~, next_dec.bytes[0..next_dec.len]^)!;
    push_byte(out~, 10u8)!;

    var idx: i64 = 0;
    let count = list.items.len();
    while idx < count {
        let item = list.items.at(idx);
        let id_dec = int.format_i64(item.id);
        push_slice(out~, id_dec.bytes[0..id_dec.len]^)!;
        push_byte(out~, 9u8)!;
        if item.done {
            push_byte(out~, 49u8)!;
        } else {
            push_byte(out~, 48u8)!;
        }
        push_byte(out~, 9u8)!;
        escape_title(out~, string.as_bytes(item.title^))!;
        push_byte(out~, 10u8)!;
        idx += 1;
    }
    return out;
}

fn make_temp_path(store_path: [u8]^) -> Vec<u8>!TodoError {
    var tmp: Vec<u8> = Vec.new();
    push_slice(tmp~, store_path)!;
    push_slice(tmp~, ".tmp")!;
    return tmp;
}

pub fn save_atomic(store_path: [u8]^, list: TodoList^) -> ()!TodoError {
    let parent_dir = path.parent(store_path);
    if parent_dir.len() > 0 {
        fs.mkdir_all(parent_dir) match {
            .ok(_) => {},
            .err(_) => { return .err(TodoError.Io); }
        };
    }
    let payload = serialize_list(list)!;
    let tmp_path = make_temp_path(store_path)!;
    fs.write_bytes(tmp_path.as_slice(), payload.as_slice()) match {
        .ok(_) => {},
        .err(_) => {
            let _ = fs.remove_file(tmp_path.as_slice());
            return .err(TodoError.Io);
        }
    };
    fs.rename(tmp_path.as_slice(), store_path) match {
        .ok(_) => { return (); },
        .err(_) => {
            let _ = fs.remove_file(tmp_path.as_slice());
            return .err(TodoError.Io);
        }
    };
}
