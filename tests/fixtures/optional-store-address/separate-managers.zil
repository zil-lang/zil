struct Item { data: Vec<u8>, value: i64, }
struct Map { items: Vec<Item>, }

fn get<@s>(map: Map^s, index: i64) -> Option<Item^s> {
    if index < 0 || index >= map.items.len() {
        return Option::<Item^s>.None();
    }
    let entry = map.items.at(index);
    return Option::<Item^s>.Some(entry);
}

fn result() -> i64 {
    var items: Vec<Item> = Vec.new();
    if !items.reserve(2) { return 1; }
    items.push(Item { data: Vec.new(), value: 42 });
    var map = Map { items: items };
    let found = get(map^, 0);
    var others: Vec<Item> = Vec.new();
    if !others.reserve(2) { return 1; }
    others.push(Item { data: Vec.new(), value: 11 });
    var other = Map { items: others };
    other.items.push(Item { data: Vec.new(), value: 12 });
    var observed: i64 = 0;
    found match {
        Option.Some(value) => { observed = value.value; }
        Option.None() => {}
    };
    map.items.push(Item { data: Vec.new(), value: 8 });
    return observed;
}

fn main() -> i32 { return i32(result() - 42); }
