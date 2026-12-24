// Fixed-capacity i64-key open-addressed map with collision resolution.
struct Entry { key: i64, value: i64, }
pub struct I64HashMap { entries: Vec<Entry>, buckets: Vec<i64>, limit: i64, }
pub enum Error { Capacity, Allocation, Internal, }
pub struct Pair { pub key: i64, pub value: i64, }
struct Slot { found: bool, bucket: i64, entry: i64, }

fn locate(map: I64HashMap^, key: i64) -> Slot {
    let count = map.buckets.len();
    var at = key % count;
    if at < 0 { at += count; }
    var first: i64 = -1;
    var seen: i64 = 0;
    while seen < count {
        let marker = bucket_at(map, at);
        if marker == 0 {
            if first >= 0 { return Slot { found: false, bucket: first, entry: -1 }; }
            return Slot { found: false, bucket: at, entry: -1 };
        }
        if marker < 0 {
            if first < 0 { first = at; }
        } else {
            let item = map.entries.at(marker - 1).*;
            if key == item.key { return Slot { found: true, bucket: at, entry: marker - 1 }; }
        }
        at += 1;
        if at == count { at = 0; }
        seen += 1;
    }
    if first >= 0 { return Slot { found: false, bucket: first, entry: -1 }; }
    return Slot { found: false, bucket: -1, entry: -1 };
}

fn bucket_at(map: I64HashMap^, index: i64) -> i64 { return map.buckets.at(index).*; }
fn set_entry(map: I64HashMap~, index: i64, value: Entry) { let slot = map.entries.at_mut(index); slot.* = value; }
fn set_bucket(map: I64HashMap~, index: i64, marker: i64) { let slot = map.buckets.at_mut(index); slot.* = marker; }
fn value_at(map: I64HashMap^, index: i64) -> i64 { let entry = map.entries.at(index).*; return entry.value; }

pub fn with_capacity(limit: i64) -> I64HashMap!Error {
    if limit < 0 || limit > 4611686018427387903 { return .err(Error.Capacity); }
    var entries: Vec<Entry> = Vec.new();
    var buckets: Vec<i64> = Vec.new();
    let slots = limit * 2 + 1;
    if !entries.reserve(limit) { return .err(Error.Allocation); }
    if !buckets.reserve(slots) { return .err(Error.Allocation); }
    var at: i64 = 0;
    while at < slots {
        buckets.try_push(0) match {
            .err(_) => { return .err(Error.Internal); },
            .ok(_) => {}
        };
        at += 1;
    }
    return I64HashMap { entries: entries, buckets: buckets, limit: limit };
}

pub fn len(map: I64HashMap^) -> i64 { return map.entries.len(); }

// Dense insertion-order snapshot. Removal may move the last pair into a gap.
pub fn at(map: I64HashMap^, index: i64) -> Option<Pair> {
    if index < 0 || index >= map.entries.len() { return Option.None; }
    let entry = map.entries.at(index).*;
    return Option.Some(Pair { key: entry.key, value: entry.value });
}

pub fn get(map: I64HashMap^, key: i64) -> Option<i64> {
    let found = locate(map, key);
    if !found.found { return Option::<i64>.None(); }
    let entry = map.entries.at(found.entry).*;
    return Option::<i64>.Some(entry.value);
}

pub fn insert(map: I64HashMap~, key: i64, value: i64) -> Option<i64>!Error {
    let found = locate(map, key);
    if found.found {
        let previous = value_at(map, found.entry);
        set_entry(map, found.entry, Entry { key: key, value: value });
        return Option::<i64>.Some(previous);
    }
    if map.entries.len() >= map.limit || found.bucket < 0 { return .err(Error.Capacity); }
    let at = map.entries.len();
    map.entries.try_push(Entry { key: key, value: value }) match {
        .err(_) => { return .err(Error.Internal); },
        .ok(_) => {}
    };
    set_bucket(map, found.bucket, at + 1);
    return Option::<i64>.None();
}

pub fn remove(map: I64HashMap~, key: i64) -> Option<i64>!Error {
    let found = locate(map, key);
    if !found.found { return Option::<i64>.None(); }
    let length = map.entries.len();
    let old = value_at(map, found.entry);
    map.entries.pop() match {
        Option.None() => { return .err(Error.Internal); },
        Option.Some(last) => {
            set_bucket(map, found.bucket, -1);
            if found.entry < length - 1 {
                set_entry(map, found.entry, last);
                var at: i64 = 0;
                while at < map.buckets.len() {
                    if bucket_at(map, at) == length {
                        set_bucket(map, at, found.entry + 1);
                        break;
                    }
                    at += 1;
                }
                if at == map.buckets.len() { return .err(Error.Internal); }
            }
            return Option::<i64>.Some(old);
        }
    };
}
