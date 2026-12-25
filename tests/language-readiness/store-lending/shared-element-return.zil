struct Item { data: Vec<u8>, value: i64, }
struct Map { items: Vec<Item>, }

fn at(map: Map^, index: i64) -> i64^ {
    let entry = map.items.at(index);
    return entry.value^;
}

fn result() -> i64 {
    var items: Vec<Item> = Vec.new();
    if !items.reserve(2) { return 1; }
    items.push(Item { data: Vec.new(), value: 42 });
    var map = Map { items: items };
    let value = at(map^, 0);
    var other = Map { items: Vec.new() };
    other.items.reserve(1);
    let observed = value.*;
    map.items.push(Item { data: Vec.new(), value: 8 });
    return observed;
}
