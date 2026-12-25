struct Entry<K, V> { pub key: K, pub value: V, }
trait KeyEq { fn same(self: Self^, other: Self^) -> bool; }
struct Key { data: Vec<u8>, id: i64, }
impl KeyEq for Key { fn same(self: Self^, other: Self^) -> bool { return self.id == other.id; } }
struct Value { data: Vec<u8>, number: i64, }
struct Map<K: KeyEq, V> { items: Vec<Entry<K, V>>, }

fn at<@s, K: KeyEq, V>(map: Map<K, V>^s, index: i64) -> V^s {
    let entry = map.items.at(index);
    return entry.value^;
}

fn result() -> i64 {
    var items: Vec<Entry<Key, Value>> = Vec.new();
    if !items.reserve(2) { return 1; }
    items.push(Entry::<Key, Value> { key: Key { data: Vec.new(), id: 7 }, value: Value { data: Vec.new(), number: 42 } });
    var map = Map::<Key, Value> { items: items };
    let value = at::<Key, Value>(map^, 0);
    let observed = value.number;
    map.items.push(Entry::<Key, Value> { key: Key { data: Vec.new(), id: 8 }, value: Value { data: Vec.new(), number: 9 } });
    return observed;
}
