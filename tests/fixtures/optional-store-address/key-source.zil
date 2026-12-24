struct Item { data: Vec<u8>, value: i64, }
struct Map { items: Vec<Item>, }

fn get<@s>(map: Map^s, index: i64, key: Item^) -> Option<Item^s> {
    if key.value < 0 { return Option::<Item^s>.None(); }
    if index < 0 || index >= map.items.len() {
        return Option::<Item^s>.None();
    }
    let entry = map.items.at(index);
    return Option::<Item^s>.Some(entry);
}

fn inspect<@s>(found: Option<Item^s>) -> i64 {
    found match {
        Option.Some(value) => { return value.value; }
        Option.None() => { return -1; }
    };
}

fn result() -> i64 {
    var items: Vec<Item> = Vec.new();
    if !items.reserve(2) { return 1; }
    items.push(Item { data: Vec.new(), value: 42 });
    var map = Map { items: items };
    let query = Item { data: Vec.new(), value: 7 };
    let found = get(map^, 0, query^);
    let observed = inspect(found);
    map.items.push(Item { data: Vec.new(), value: 8 });
    return observed;
}

fn main() -> i32 { return i32(result() - 42); }
