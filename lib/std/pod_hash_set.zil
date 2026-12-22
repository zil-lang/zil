import std.pod_hash_map

// A nominal set for Copy keys. It shares the map's probing and transactional
// rehash engine while keeping value writes out of its API.
pub struct PodHashSet<K: Copy> { state: pod_hash_map.PodHashMap<K, bool> }

pub fn with_capacity<K: Copy>(capacity: i64) -> PodHashSet<K>!pod_hash_map.Error {
    let state = pod_hash_map.with_capacity::<K, bool>(capacity)!
    return PodHashSet::<K> { state: state }
}

pub fn len<K: Copy>(set: PodHashSet<K>^) -> i64 { return pod_hash_map.len::<K, bool>(set.state^) }
pub fn capacity<K: Copy>(set: PodHashSet<K>^) -> i64 { return pod_hash_map.capacity::<K, bool>(set.state^) }

pub fn key_at<K: Copy>(set: PodHashSet<K>^, index: i64) -> Option<K> {
    pod_hash_map.at::<K, bool>(set.state^, index) match {
        Option.None() => { return Option::<K>.None() },
        Option.Some(pair) => { return Option::<K>.Some(pair.key) }
    }
}

pub fn contains<K: Copy, E: Fn^(K, K) -> bool, H: Fn^(K) -> i64>(set: PodHashSet<K>^, key: K, equals: E^, hash: H^) -> bool {
    pod_hash_map.get(set.state^, key, equals, hash) match {
        Option.None() => { return false },
        Option.Some(_) => { return true }
    }
}

pub fn insert<K: Copy, E: Fn^(K, K) -> bool, H: Fn^(K) -> i64>(set: PodHashSet<K>~, key: K, equals: E^, hash: H^) -> bool!pod_hash_map.Error {
    let old = pod_hash_map.insert(set.state~, key, true, equals, hash)!
    old match {
        Option.None() => { return true },
        Option.Some(_) => { return false }
    }
}

pub fn insert_growing<K: Copy, E: Fn^(K, K) -> bool, H: Fn^(K) -> i64>(set: PodHashSet<K>~, key: K, equals: E^, hash: H^) -> bool!pod_hash_map.Error {
    let old = pod_hash_map.insert_growing(set.state~, key, true, equals, hash)!
    old match {
        Option.None() => { return true },
        Option.Some(_) => { return false }
    }
}

pub fn reserve<K: Copy, E: Fn^(K, K) -> bool, H: Fn^(K) -> i64>(set: PodHashSet<K>~, capacity: i64, equals: E^, hash: H^) -> void!pod_hash_map.Error {
    return pod_hash_map.reserve(set.state~, capacity, equals, hash)
}

pub fn remove<K: Copy, E: Fn^(K, K) -> bool, H: Fn^(K) -> i64>(set: PodHashSet<K>~, key: K, equals: E^, hash: H^) -> bool!pod_hash_map.Error {
    let old = pod_hash_map.remove(set.state~, key, equals, hash)!
    old match {
        Option.None() => { return false },
        Option.Some(_) => { return true }
    }
}

pub fn clear<K: Copy>(set: PodHashSet<K>~) -> i64 { return pod_hash_map.clear::<K, bool>(set.state~) }
