// A finite map with complete owning keys and values. KeyEq must be stable for
// stored keys. Replacement may move an entry to the end of iteration order.
import std.owning_entries;

pub trait KeyEq { fn same(self: Self^, other: Self^) -> bool; }
pub struct OwningMap<K: KeyEq, V> {
    items: Vec<owning_entries.Entry<K, V>>,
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

pub fn new<K: KeyEq, V>() -> OwningMap<K, V> {
    return OwningMap::<K, V> { items: Vec.new() };
}

pub fn len<K: KeyEq, V>(map: OwningMap<K, V>^) -> i64 {
    return map.items.len();
}

// The returned index is a snapshot. A later mutation may move entries.
pub fn find<K: KeyEq, V>(map: OwningMap<K, V>^, key: K^) -> i64 {
    var at: i64 = 0;
    while at < map.items.len() {
        let entry = map.items.at(at);
        let stored = entry.key^;
        if stored.same(key) { return at; }
        at += 1;
    }
    return -1;
}

pub fn contains<K: KeyEq, V>(map: OwningMap<K, V>^, key: K^) -> bool {
    return find::<K, V>(map, key) >= 0;
}

// A Copy value can be read without moving its owning key. For shared windows
// use get; take transfers the complete old Entry.
pub fn get_copy<K: KeyEq, V: Copy>(map: OwningMap<K, V>^, key: K^) -> Option<V> {
    let at = find::<K, V>(map, key);
    if at < 0 { return Option::<V>.None(); }
    let entry = map.items.at(at);
    return Option::<V>.Some(entry.value);
}

// A shared value window remains tied to the actual map Vec until its last use.
pub fn get<@s, K: KeyEq, V>(map: OwningMap<K, V>^s, key: K^) -> Option<V^s> {
    let at = find::<K, V>(map, key);
    if at < 0 { return Option::<V^s>.None(); }
    let entry = map.items.at(at);
    return Option::<V^s>.Some(entry.value^);
}

// A failed reserve or suffix preparation returns the original incoming Entry
// while preserving all old map entries. A successful replacement consumes and
// cleans the old Entry exactly once. After removal, the existing capacity has
// one spare slot, so the final push cannot allocate or recoverably fail.
pub fn insert_or_replace<K: KeyEq, V>(map: OwningMap<K, V>~, entry: owning_entries.Entry<K, V>) -> bool!owning_entries.Entry<K, V> {
    let at = find::<K, V>(map, entry.key^);
    if at >= 0 {
        vec_remove_at::<owning_entries.Entry<K, V>>(map.items~, at) match {
            .err(_) => { return .err(entry); },
            .ok(old) => { map.items.try_push(entry)!; return true; }
        };
    }
    let length = map.items.len();
    if length >= 4611686018427387903 || !map.items.reserve(length + 1) { return .err(entry); }
    map.items.try_push(entry) match {
        .err(original) => { return .err(original); },
        .ok(_) => { return false; }
    };
}

// Returns the old Entry with replaced=true, or returns the original incoming
// Entry with replaced=false when the key is missing or suffix preparation
// fails. The status is a separate caller-owned Copy slot because both outcomes
// transfer the same complete Entry type. A successful remove frees one slot.
pub fn replace_existing<K: KeyEq, V>(map: OwningMap<K, V>~, entry: owning_entries.Entry<K, V>, replaced: bool~) -> owning_entries.Entry<K, V> {
    replaced.* = false;
    let at = find::<K, V>(map, entry.key^);
    if at < 0 { return entry; }
    vec_remove_at::<owning_entries.Entry<K, V>>(map.items~, at) match {
        .err(_) => { return entry; },
        .ok(old) => {
            map.items.try_push(entry) match {
                .err(original) => { _ = map.items.try_push(old); return original; },
                .ok(_) => { replaced.* = true; return old; }
            }
        }
    };
}

// A miss leaves the map unchanged; a hit transfers the actual key and value.
pub fn take<K: KeyEq, V>(map: OwningMap<K, V>~, key: K^) -> owning_entries.Entry<K, V>!() {
    let at = find::<K, V>(map, key);
    if at < 0 { return .err(()); }
    return vec_remove_at::<owning_entries.Entry<K, V>>(map.items~, at);
}
