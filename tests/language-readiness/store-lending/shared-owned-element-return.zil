struct Item { data: Vec<u8>, value: i64, }
struct Map { items: Vec<Item>, }

fn at<@s>(map: Map^s, index: i64) -> Item^s {
    return map.items.at(index);
}

fn result() -> i64 {
    var items: Vec<Item> = Vec.new();
    if !items.reserve(2) { return 1; }
    items.push(Item { data: Vec.new(), value: 42 });
    var map = Map { items: items };
    let value = at(map^, 0);
    let observed = value.value;
    map.items.push(Item { data: Vec.new(), value: 8 });
    return observed;
}
