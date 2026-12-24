import std.cmp;

// Open-addressed map for Copy keys and values. insert keeps its
// fixed-capacity contract; reserve and insert_growing prepare a complete rehash.
// Equal keys must have equal hashes. Equality and hash stay stable for stored keys.
// Collisions use equality; signed hashes are normalized before probing.
struct Entry<K: Copy, V: Copy> { key: K, value: V, }
pub struct PodHashMap<K: Copy, V: Copy> { entries: Vec<Entry<K, V>>, buckets: Vec<i64>, limit: i64, }
pub enum Error { Capacity, Allocation, Internal, }
pub struct Pair<K: Copy, V: Copy> { pub key: K, pub value: V, }
struct Slot { found: bool, bucket: i64, entry: i64, }

fn locate<K, V, E: Fn^(K, K) -> bool, H: Fn^(K) -> i64>(map: PodHashMap<K, V>^, key: K, equals: E^, hash: H^) -> Slot {
    let count = map.buckets.len();
    var at = hash(key) % count;
    if at < 0 { at += count; }
    var first: i64 = -1;
    var seen: i64 = 0;
    while seen < count {
        let marker = bucket_at::<K, V>(map, at);
        if marker == 0 {
            if first >= 0 { return Slot { found: false, bucket: first, entry: -1 }; }
            return Slot { found: false, bucket: at, entry: -1 };
        }
        if marker < 0 {
            if first < 0 { first = at; }
        } else {
            let item = map.entries.at(marker - 1).*;
            if equals(key, item.key) { return Slot { found: true, bucket: at, entry: marker - 1 }; }
        }
        at += 1;
        if at == count { at = 0; }
        seen += 1;
    }
    if first >= 0 { return Slot { found: false, bucket: first, entry: -1 }; }
    return Slot { found: false, bucket: -1, entry: -1 };
}

fn bucket_at<K, V>(map: PodHashMap<K, V>^, index: i64) -> i64 { return map.buckets.at(index).*; }
fn set_entry<K, V>(map: PodHashMap<K, V>~, index: i64, value: Entry<K, V>) { let slot = map.entries.at_mut(index); slot.* = value; }
fn set_bucket<K, V>(map: PodHashMap<K, V>~, index: i64, marker: i64) { let slot = map.buckets.at_mut(index); slot.* = marker; }
fn value_at<K, V>(map: PodHashMap<K, V>^, index: i64) -> V { let entry = map.entries.at(index).*; return entry.value; }

pub fn with_capacity<K, V>(limit: i64) -> PodHashMap<K, V>!Error {
    if limit < 0 || limit > 4611686018427387903 { return .err(Error.Capacity); }
    var entries: Vec<Entry<K, V>> = Vec.new();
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
    return PodHashMap::<K, V> { entries: entries, buckets: buckets, limit: limit };
}

pub fn len<K, V>(map: PodHashMap<K, V>^) -> i64 { return map.entries.len(); }
pub fn capacity<K, V>(map: PodHashMap<K, V>^) -> i64 { return map.limit; }

// Dense-slot snapshot. Removal may move the last pair into a gap.
pub fn at<K, V>(map: PodHashMap<K, V>^, index: i64) -> Option<Pair<K, V>> {
    if index < 0 || index >= map.entries.len() { return Option::<Pair<K, V>>.None(); }
    let entry = map.entries.at(index).*;
    return Option::<Pair<K, V>>.Some(Pair::<K, V> { key: entry.key, value: entry.value });
}

pub fn get<K, V, E: Fn^(K, K) -> bool, H: Fn^(K) -> i64>(map: PodHashMap<K, V>^, key: K, equals: E^, hash: H^) -> Option<V> {
    let found = locate(map, key, equals, hash);
    if !found.found { return Option::<V>.None(); }
    let entry = map.entries.at(found.entry).*;
    return Option::<V>.Some(entry.value);
}

pub fn insert<K, V, E: Fn^(K, K) -> bool, H: Fn^(K) -> i64>(map: PodHashMap<K, V>~, key: K, value: V, equals: E^, hash: H^) -> Option<V>!Error {
    let found = locate(map, key, equals, hash);
    if found.found {
        let previous = value_at::<K, V>(map, found.entry);
        set_entry::<K, V>(map, found.entry, Entry::<K, V> { key: key, value: value });
        return Option::<V>.Some(previous);
    }
    if map.entries.len() >= map.limit || found.bucket < 0 { return .err(Error.Capacity); }
    let at = map.entries.len();
    map.entries.try_push(Entry::<K, V> { key: key, value: value }) match {
        .err(_) => { return .err(Error.Internal); },
        .ok(_) => {}
    };
    set_bucket::<K, V>(map, found.bucket, at + 1);
    return Option::<V>.None();
}

pub fn remove<K, V, E: Fn^(K, K) -> bool, H: Fn^(K) -> i64>(map: PodHashMap<K, V>~, key: K, equals: E^, hash: H^) -> Option<V>!Error {
    let found = locate(map, key, equals, hash);
    if !found.found { return Option::<V>.None(); }
    let length = map.entries.len();
    let old = value_at::<K, V>(map, found.entry);
    map.entries.pop() match {
        Option.None() => { return .err(Error.Internal); },
        Option.Some(last) => {
            set_bucket::<K, V>(map, found.bucket, -1);
            if found.entry < length - 1 {
                set_entry::<K, V>(map, found.entry, last);
                var at: i64 = 0;
                while at < map.buckets.len() {
                    if bucket_at::<K, V>(map, at) == length {
                        set_bucket::<K, V>(map, at, found.entry + 1);
                        break;
                    }
                    at += 1;
                }
                if at == map.buckets.len() { return .err(Error.Internal); }
            }
            return Option::<V>.Some(old);
        }
    };
}

// capacity is an absolute entry count. Every allocation and rehash operation
// finishes in a separate owner before the original fields are replaced.
pub fn reserve<K, V, E: Fn^(K, K) -> bool, H: Fn^(K) -> i64>(map: PodHashMap<K, V>~, capacity: i64, equals: E^, hash: H^) -> ()!Error {
    if capacity < 0 || capacity > 4611686018427387903 { return .err(Error.Capacity); }
    if capacity <= map.limit { return (); }
    let created = with_capacity::<K, V>(capacity)!;
    var prepared: PodHashMap<K, V> = created;
    var at: i64 = 0;
    while at < map.entries.len() {
        let entry = map.entries.at(at).*;
        insert(prepared~, entry.key, entry.value, equals, hash) match {
            .err(_) => { return .err(Error.Internal); },
            .ok(_) => {}
        };
        at += 1;
    }
    map.entries = prepared.entries;
    map.buckets = prepared.buckets;
    map.limit = capacity;
    return ();
}

// Replacing an existing key never grows. A new key grows geometrically, with
// checked arithmetic; failed preparation keeps the map and caller's Copy value.
pub fn insert_growing<K, V, E: Fn^(K, K) -> bool, H: Fn^(K) -> i64>(map: PodHashMap<K, V>~, key: K, value: V, equals: E^, hash: H^) -> Option<V>!Error {
    if map.entries.len() >= map.limit {
        let found = locate(map, key, equals, hash);
        if found.found { return insert(map, key, value, equals, hash); }
        if map.limit >= 4611686018427387903 { return .err(Error.Capacity); }
        var next: i64 = 1;
        if map.limit > 2305843009213693951 {
            next = 4611686018427387903;
        } else {
            if map.limit > 0 { next = map.limit * 2; }
        }
        reserve(map, next, equals, hash)!;
    }
    return insert(map, key, value, equals, hash);
}

// Protocol-driven operations using `std.cmp.Eq` and `std.cmp.Hash` (no callback arguments).
pub fn get_eq<K: cmp.Eq + cmp.Hash, V>(map: PodHashMap<K, V>^, key: K) -> Option<V> {
    let equals = (a: K, b: K) => a.eq(b^);
    let hash = (a: K) => a.hash();
    return get(map, key, equals^, hash^);
}

pub fn insert_eq<K: cmp.Eq + cmp.Hash, V>(map: PodHashMap<K, V>~, key: K, value: V) -> Option<V>!Error {
    let equals = (a: K, b: K) => a.eq(b^);
    let hash = (a: K) => a.hash();
    return insert(map, key, value, equals^, hash^);
}

pub fn remove_eq<K: cmp.Eq + cmp.Hash, V>(map: PodHashMap<K, V>~, key: K) -> Option<V>!Error {
    let equals = (a: K, b: K) => a.eq(b^);
    let hash = (a: K) => a.hash();
    return remove(map, key, equals^, hash^);
}

pub fn reserve_eq<K: cmp.Eq + cmp.Hash, V>(map: PodHashMap<K, V>~, capacity: i64) -> ()!Error {
    let equals = (a: K, b: K) => a.eq(b^);
    let hash = (a: K) => a.hash();
    return reserve(map, capacity, equals^, hash^);
}

pub fn insert_growing_eq<K: cmp.Eq + cmp.Hash, V>(map: PodHashMap<K, V>~, key: K, value: V) -> Option<V>!Error {
    let equals = (a: K, b: K) => a.eq(b^);
    let hash = (a: K) => a.hash();
    return insert_growing(map, key, value, equals^, hash^);
}

// Keep both allocations for reuse and reset tombstones as well as dense rows.
pub fn clear<K, V>(map: PodHashMap<K, V>~) -> i64 {
    let count = map.entries.len();
    map.entries.clear();
    var at: i64 = 0;
    while at < map.buckets.len() {
        set_bucket::<K, V>(map, at, 0);
        at += 1;
    }
    return count;
}
