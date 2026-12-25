// Owned UTF-8 keys with Copy i64 values. A failed insert returns its key.
// Entries stay in insertion order; deletion may allocate to preserve it.
import std.string;

pub enum Failure { Capacity, Allocation, Internal, }
pub struct InsertError { pub key: string.String, pub reason: Failure, }
pub struct Put { pub replaced: bool, pub previous: i64, }
pub struct StringMap { keys: Vec<string.String>, values: Vec<i64>, }

fn vec_remove_at<T>(items: Vec<T>~, index: i64) -> T!() {
    let length = items.len();
    if index < 0 || index >= length { return .err(()); }
    var suffix: Vec<T> = Vec.new();
    if !suffix.reserve(length - index - 1) { return .err(()); }
    while items.len() > index + 1 {
        items.pop() match {
            Option.None() => { return .err(()); },
            Option.Some(value) => { suffix.push(value) }
        };
    }
    items.pop() match {
        Option.None() => { return .err(()); },
        Option.Some(removed) => {
            while suffix.len() > 0 {
                suffix.pop() match {
                    Option.None() => { return .err(()); },
                    Option.Some(value) => { items.push(value) }
                };
            }
            return removed;
        }
    };
}

fn index_bytes(keys: Vec<string.String>^, target: [u8]^) -> i64 {
    var at: i64 = 0;
    while at < keys.len() {
        let stored = keys.at(at);
        let a = string.as_bytes(stored);
        if a.len() == target.len() {
            var part: i64 = 0;
            while part < a.len() && a[part] == target[part] { part += 1; }
            if part == a.len() { return at; }
        }
        at += 1;
    }
    return -1;
}

fn index(keys: Vec<string.String>^, key: string.String^) -> i64 {
    return index_bytes(keys, string.as_bytes(key));
}

fn at_value(items: Vec<i64>^, at: i64) -> i64 { return items.at(at).*; }
fn set_value(items: Vec<i64>~, at: i64, value: i64) { let slot = items.at_mut(at); slot.* = value; }

pub fn new() -> StringMap { return StringMap { keys: Vec.new(), values: Vec.new() }; }
pub fn len(map: StringMap^) -> i64 { return map.keys.len(); }

pub fn get(map: StringMap^, key: string.String^) -> Option<i64> {
    let at = index(map.keys^, key);
    if at < 0 { return Option.None; }
    return Option.Some(at_value(map.values^, at));
}

pub fn get_str<@a>(map: StringMap^, key: string.Str<@a>) -> Option<i64> {
    let at = index_bytes(map.keys^, string.str_as_bytes(key));
    if at < 0 { return Option.None; }
    return Option.Some(at_value(map.values^, at));
}

pub fn key_at<@a>(map: StringMap^a, index: i64) -> Option<string.Str<@a>> {
    if index < 0 || index >= map.keys.len() { return Option::<string.Str<@a>>.None(); }
    let key = map.keys.at(index);
    return Option::<string.Str<@a>>.Some(string.as_str(key));
}

// Indexed traversal preserves insertion order. Cloning makes the returned key
// independent of later map mutation; a short limit or allocation failure is
// reported by std.string, and an invalid index reports Range.
pub fn key_clone_at(map: StringMap^, index: i64, byte_limit: i64) -> string.String!string.Error {
    if index < 0 || index >= map.keys.len() { return .err(string.Error.Range); }
    let key = map.keys.at(index);
    return string.clone(key, byte_limit);
}

pub fn value_at(map: StringMap^, index: i64) -> Option<i64> {
    if index < 0 || index >= map.values.len() { return Option.None; }
    return Option.Some(at_value(map.values^, index));
}

// Allocation failure preserves entries and returns the key; earlier successful
// reserve operations may already have increased one Vec capacity.
pub fn insert(map: StringMap~, key: string.String, value: i64) -> Put!InsertError {
    let at = index(map.keys^, key^);
    if at >= 0 {
        // A duplicate retains its original key and consumes the incoming key.
        let prior = at_value(map.values^, at);
        set_value(map.values~, at, value);
        return Put { replaced: true, previous: prior };
    }
    let length = map.keys.len();
    var current = map.keys.capacity();
    if map.values.capacity() > current { current = map.values.capacity(); }
    if length == map.keys.capacity() || length == map.values.capacity() {
        if current > 4611686018427387903 { return .err(InsertError { key: key, reason: Failure.Capacity }); }
        var next: i64 = 8;
        if current >= 8 { next = current * 2; }
        if !map.keys.reserve(next) { return .err(InsertError { key: key, reason: Failure.Allocation }); }
        if !map.values.reserve(next) { return .err(InsertError { key: key, reason: Failure.Allocation }); }
    }
    // Push the Copy value first. If the owning key push fails, its error
    // returns the original key and the value slot can be rolled back.
    map.values.try_push(value) match {
        .err(_) => { return .err(InsertError { key: key, reason: Failure.Internal }); },
        .ok(_) => {}
    };
    map.keys.try_push(key) match {
        .ok(_) => { return Put { replaced: false, previous: 0 }; },
        .err(original) => {
            map.values.pop();
            return .err(InsertError { key: original, reason: Failure.Internal });
        }
    };
}

pub fn remove(map: StringMap~, key: string.String^) -> Option<i64>!Failure {
    let at = index(map.keys^, key);
    if at < 0 { return Option.None; }
    vec_remove_at::<string.String>(map.keys~, at) match {
        .err(_) => { return .err(Failure.Allocation); },
        .ok(_) => {}
    };
    let old = at_value(map.values^, at);
    var pos = at;
    while pos < map.values.len() - 1 {
        let next = at_value(map.values^, pos + 1);
        set_value(map.values~, pos, next);
        pos += 1;
    }
    map.values.pop() match {
        Option.Some(_) => { return Option.Some(old); },
        Option.None() => { return .err(Failure.Internal); }
    };
}
