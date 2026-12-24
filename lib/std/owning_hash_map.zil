// Owning open-addressed map. Key equality/hash must remain stable while stored;
// equal keys must have equal hashes. Buckets own indices, never borrowed keys.
import std.owning_entries;
import std.owning_map;

pub trait KeyHash { fn hash(self: Self^) -> i64; }
pub enum Error { Capacity, Allocation, Internal, }
struct Slot { bucket: i64, entry: i64, }

pub struct OwningHashMap<K: owning_map.KeyEq + KeyHash, V> {
    entries: Vec<owning_entries.Entry<K, V>>,
    buckets: Vec<i64>,
    limit: i64,
}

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

pub fn new<K: owning_map.KeyEq + KeyHash, V>() -> OwningHashMap<K, V> {
    return OwningHashMap::<K, V> { entries: Vec.new(), buckets: Vec.new(), limit: 0 };
}

pub fn len<K: owning_map.KeyEq + KeyHash, V>(map: OwningHashMap<K, V>^) -> i64 { return map.entries.len(); }
pub fn capacity<K: owning_map.KeyEq + KeyHash, V>(map: OwningHashMap<K, V>^) -> i64 { return map.limit; }

fn locate<K: owning_map.KeyEq + KeyHash, V>(map: OwningHashMap<K, V>^, key: K^) -> Slot {
    let count = map.buckets.len();
    if count == 0 { return Slot { bucket: -1, entry: -1 }; }
    var at = key.hash() % count;
    if at < 0 { at += count; }
    var first: i64 = -1;
    var seen: i64 = 0;
    while seen < count {
        let marker = map.buckets.at(at).*;
        if marker == 0 {
            if first >= 0 { return Slot { bucket: first, entry: -1 }; }
            return Slot { bucket: at, entry: -1 };
        }
        if marker < 0 { if first < 0 { first = at; } }
        else {
            let entry = map.entries.at(marker - 1);
            let stored = entry.key^;
            if stored.same(key) { return Slot { bucket: at, entry: marker - 1 }; }
        }
        at += 1;
        if at == count { at = 0; }
        seen += 1;
    }
    return Slot { bucket: first, entry: -1 };
}

pub fn contains<K: owning_map.KeyEq + KeyHash, V>(map: OwningHashMap<K, V>^, key: K^) -> bool {
    let found = locate::<K, V>(map, key);
    return found.entry >= 0;
}

pub fn get<@s, K: owning_map.KeyEq + KeyHash, V>(map: OwningHashMap<K, V>^s, key: K^) -> Option<V^s> {
    let found = locate::<K, V>(map, key);
    if found.entry < 0 { return Option::<V^s>.None(); }
    let entry = map.entries.at(found.entry);
    return Option::<V^s>.Some(entry.value^);
}

pub fn key_at<@s, K: owning_map.KeyEq + KeyHash, V>(map: OwningHashMap<K, V>^s, index: i64) -> Option<K^s> {
    if index < 0 || index >= map.entries.len() { return Option::<K^s>.None(); }
    let entry = map.entries.at(index);
    return Option::<K^s>.Some(entry.key^);
}

// Prepare every fallible bucket operation first. The entries reserve is the
// last allocation; failure leaves all old entries, indices and capacity intact.
pub fn reserve<K: owning_map.KeyEq + KeyHash, V>(map: OwningHashMap<K, V>~, capacity: i64) -> ()!Error {
    if capacity < 0 || capacity > 4611686018427387903 { return .err(Error.Capacity); }
    if capacity <= map.limit { return (); }
    var buckets: Vec<i64> = Vec.new();
    let count = capacity * 2 + 1;
    if !buckets.reserve(count) { return .err(Error.Allocation); }
    var at: i64 = 0;
    while at < count {
        buckets.try_push(0) match { .err(_) => { return .err(Error.Internal); }, .ok(_) => {} };
        at += 1;
    }
    at = 0;
    while at < map.entries.len() {
        let entry = map.entries.at(at);
        let key = entry.key^;
        var bucket = key.hash() % count;
        if bucket < 0 { bucket += count; }
        while buckets.at(bucket).* != 0 { bucket += 1; if bucket == count { bucket = 0; } }
        let place = buckets.at_mut(bucket);
        place.* = at + 1;
        at += 1;
    }
    if !map.entries.reserve(capacity) { return .err(Error.Allocation); }
    map.buckets = buckets;
    map.limit = capacity;
    return ();
}

// Removal preserves dense order. Preparing the suffix can fail before any
// move. Reindexing is O(capacity); successful lookup remains hash based.
fn reindex_removed<K: owning_map.KeyEq + KeyHash, V>(map: OwningHashMap<K, V>~, removed: i64) {
    var at: i64 = 0;
    while at < map.buckets.len() {
        let place = map.buckets.at_mut(at);
        if place.* == removed + 1 { place.* = -1; }
        else { if place.* > removed + 1 { place.* -= 1; } }
        at += 1;
    }
}

pub fn take<K: owning_map.KeyEq + KeyHash, V>(map: OwningHashMap<K, V>~, key: K^) -> owning_entries.Entry<K, V>!() {
    let found = locate::<K, V>(map, key);
    if found.entry < 0 { return .err(()); }
    let old = vec_remove_at::<owning_entries.Entry<K, V>>(map.entries~, found.entry)!;
    reindex_removed::<K, V>(map, found.entry);
    return old;
}

// Error returns the complete incoming key and value. New keys grow
// geometrically; replacing an existing key does not grow or rehash.
pub fn insert<K: owning_map.KeyEq + KeyHash, V>(map: OwningHashMap<K, V>~, entry: owning_entries.Entry<K, V>) -> bool!owning_entries.Entry<K, V> {
    let found = locate::<K, V>(map, entry.key^);
    if found.entry >= 0 {
        vec_remove_at::<owning_entries.Entry<K, V>>(map.entries~, found.entry) match {
            .err(_) => { return .err(entry); },
            .ok(old) => {
                reindex_removed::<K, V>(map, found.entry);
                let index = map.entries.len();
                map.entries.try_push(entry) match { .err(original) => { return .err(original); }, .ok(_) => {} };
                let place = map.buckets.at_mut(found.bucket);
                place.* = index + 1;
                return true;
            }
        };
    }
    if map.entries.len() >= map.limit {
        if map.limit >= 4611686018427387903 { return .err(entry); }
        var next: i64 = 1;
        if map.limit > 2305843009213693951 { next = 4611686018427387903; }
        else { if map.limit > 0 { next = map.limit * 2; } }
        reserve::<K, V>(map, next) match { .err(_) => { return .err(entry); }, .ok(_) => {} };
    }
    let prepared = locate::<K, V>(map, entry.key^);
    if prepared.bucket < 0 { return .err(entry); }
    let index = map.entries.len();
    map.entries.try_push(entry) match { .err(original) => { return .err(original); }, .ok(_) => {} };
    let place = map.buckets.at_mut(prepared.bucket);
    place.* = index + 1;
    return false;
}

pub fn clear<K: owning_map.KeyEq + KeyHash, V>(map: OwningHashMap<K, V>~) -> i64 {
    let count = map.entries.len();
    map.entries.clear();
    var at: i64 = 0;
    while at < map.buckets.len() { let place = map.buckets.at_mut(at); place.* = 0; at += 1; }
    return count;
}

// Consume the map and transfer its dense owning rows. The bucket allocation
// is released once; no key or value is copied or destroyed by this transfer.
pub fn into_entries<K: owning_map.KeyEq + KeyHash, V>(map: OwningHashMap<K, V>) -> Vec<owning_entries.Entry<K, V>> {
    return map.entries;
}
