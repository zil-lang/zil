import std.owning_hash_map;
import std.owning_map;
import std.owning_entries;

pub struct OwningHashSet<K: owning_map.KeyEq + owning_hash_map.KeyHash> {
    state: owning_hash_map.OwningHashMap<K, bool>,
}

pub fn new<K: owning_map.KeyEq + owning_hash_map.KeyHash>() -> OwningHashSet<K> {
    return OwningHashSet::<K> { state: owning_hash_map.new::<K, bool>() };
}

pub fn len<K: owning_map.KeyEq + owning_hash_map.KeyHash>(set: OwningHashSet<K>^) -> i64 {
    return owning_hash_map.len::<K, bool>(set.state^);
}

pub fn capacity<K: owning_map.KeyEq + owning_hash_map.KeyHash>(set: OwningHashSet<K>^) -> i64 {
    return owning_hash_map.capacity::<K, bool>(set.state^);
}

pub fn reserve<K: owning_map.KeyEq + owning_hash_map.KeyHash>(set: OwningHashSet<K>~, capacity: i64) -> ()!owning_hash_map.Error {
    return owning_hash_map.reserve::<K, bool>(set.state~, capacity);
}

pub fn contains<K: owning_map.KeyEq + owning_hash_map.KeyHash>(set: OwningHashSet<K>^, key: K^) -> bool {
    return owning_hash_map.contains::<K, bool>(set.state^, key);
}

pub fn key_at<@s, K: owning_map.KeyEq + owning_hash_map.KeyHash>(set: OwningHashSet<K>^s, index: i64) -> Option<K^s> {
    return owning_hash_map.key_at::<K, bool>(set.state^, index);
}

// The failed key is returned intact. Duplicate insertion consumes the old key
// exactly once and retains the new representative, matching map replacement.
pub fn insert<K: owning_map.KeyEq + owning_hash_map.KeyHash>(set: OwningHashSet<K>~, key: K) -> bool!K {
    let entry = owning_entries.Entry::<K, bool> { key: key, value: true };
    owning_hash_map.insert::<K, bool>(set.state~, entry) match {
        .err(original) => { return .err(original.key); },
        .ok(replaced) => { return !replaced; }
    };
}

pub fn take<K: owning_map.KeyEq + owning_hash_map.KeyHash>(set: OwningHashSet<K>~, key: K^) -> K!() {
    let entry = owning_hash_map.take::<K, bool>(set.state~, key)!;
    return entry.key;
}

pub fn clear<K: owning_map.KeyEq + owning_hash_map.KeyHash>(set: OwningHashSet<K>~) -> i64 {
    return owning_hash_map.clear::<K, bool>(set.state~);
}

// Transfer dense Entry<K,bool> rows for ordinary owning iteration. The key
// remains the actual owned K; extracting entry.key consumes it exactly once.
pub fn into_entries<K: owning_map.KeyEq + owning_hash_map.KeyHash>(set: OwningHashSet<K>) -> Vec<owning_entries.Entry<K, bool>> {
    return owning_hash_map.into_entries::<K, bool>(set.state);
}
