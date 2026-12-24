// Finite i64-key collection family. Growth is explicit in the error result;
// successful replacement never allocates. No key ordering is promised.
pub enum Error { Capacity, Allocation, Internal, }
pub struct Put { pub replaced: bool, pub previous: i64, }
pub struct Removal { pub found: bool, pub value: i64, }
struct Entry { key: i64, value: i64, }
pub struct I64Map { entries: Vec<Entry>, }
pub struct I64Set { entries: Vec<i64>, }

fn map_index(items: Vec<Entry>^, key: i64) -> i64 {
    var at: i64 = 0;
    while at < items.len() {
        let entry = items.at(at).*;
        if entry.key == key { return at; }
        at += 1;
    }
    return -1;
}

fn map_value(items: Vec<Entry>^, index: i64) -> i64 {
    let entry = items.at(index).*;
    return entry.value;
}

fn map_set(items: Vec<Entry>~, index: i64, item: i64) {
    let target = items.at_mut(index);
    target.value = item;
}

fn map_replace(items: Vec<Entry>~, index: i64, item: Entry) {
    let target = items.at_mut(index);
    target.* = item;
}

fn set_index(items: Vec<i64>^, key: i64) -> i64 {
    var at: i64 = 0;
    while at < items.len() {
        if items.at(at).* == key { return at; }
        at += 1;
    }
    return -1;
}

fn set_replace(items: Vec<i64>~, index: i64, item: i64) {
    let target = items.at_mut(index);
    target.* = item;
}

pub fn map_new() -> I64Map { return I64Map { entries: Vec.new() }; }
pub fn map_len(value: I64Map^) -> i64 { return value.entries.len(); }
pub fn map_capacity(value: I64Map^) -> i64 { return value.entries.capacity(); }

pub fn map_get(value: I64Map^, key: i64) -> Option<i64> {
    let index = map_index(value.entries^, key);
    if index < 0 { return Option.None; }
    return Option.Some(map_value(value.entries^, index));
}

pub fn map_insert(value: I64Map~, key: i64, item: i64) -> Put!Error {
    let index = map_index(value.entries^, key);
    if index >= 0 {
        let previous = map_value(value.entries^, index);
        map_set(value.entries~, index, item);
        return Put { replaced: true, previous: previous };
    }
    let length = value.entries.len();
    if length == value.entries.capacity() {
        let old = value.entries.capacity();
        if old > 4611686018427387903 { return .err(Error.Capacity); }
        var next: i64 = 8;
        if old >= 8 { next = old * 2; }
        if !value.entries.reserve(next) { return .err(Error.Allocation); }
    }
    value.entries.try_push(Entry { key: key, value: item }) match {
        .ok(()) => { return Put { replaced: false, previous: 0 }; },
        .err(_) => { return .err(Error.Internal); }
    };
}

pub fn map_remove(value: I64Map~, key: i64) -> Removal!Error {
    let at = map_index(value.entries^, key);
    let length = value.entries.len();
    if at < 0 { return Removal { found: false, value: 0 }; }
    let previous = map_value(value.entries^, at);
    value.entries.pop() match {
        Option.None() => { return .err(Error.Internal); },
        Option.Some(last) => {
            if at < length - 1 {
                map_replace(value.entries~, at, last);
            }
            return Removal { found: true, value: previous };
        }
    };
}

pub fn set_new() -> I64Set { return I64Set { entries: Vec.new() }; }
pub fn set_len(value: I64Set^) -> i64 { return value.entries.len(); }
pub fn set_capacity(value: I64Set^) -> i64 { return value.entries.capacity(); }

pub fn set_contains(value: I64Set^, key: i64) -> bool {
    return set_index(value.entries^, key) >= 0;
}

pub fn set_insert(value: I64Set~, key: i64) -> bool!Error {
    if set_contains(value, key) { return false; }
    let length = value.entries.len();
    if length == value.entries.capacity() {
        let old = value.entries.capacity();
        if old > 4611686018427387903 { return .err(Error.Capacity); }
        var next: i64 = 8;
        if old >= 8 { next = old * 2; }
        if !value.entries.reserve(next) { return .err(Error.Allocation); }
    }
    value.entries.try_push(key) match {
        .ok(()) => { return true; },
        .err(_) => { return .err(Error.Internal); }
    };
}

pub fn set_remove(value: I64Set~, key: i64) -> bool!Error {
    let at = set_index(value.entries^, key);
    let length = value.entries.len();
    if at < 0 { return false; }
    value.entries.pop() match {
        Option.None() => { return .err(Error.Internal); },
        Option.Some(last) => {
            if at < length - 1 {
                set_replace(value.entries~, at, last);
            }
            return true;
        }
    };
}
