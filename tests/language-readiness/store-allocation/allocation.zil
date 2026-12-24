struct Item { value: i64, tail: i64, }

fn result() -> i64 {
    var items: Vec<Item> = Vec.new();
    if !items.reserve(2) { return -101; }
    items.push(Item { value: 1234567890123456, tail: 17 });
    items.push(Item { value: 2345678901234567, tail: 29 });
    if items.reserve(-1) || items.reserve(9223372036854775807) { return -102; }
    let grown = items.reserve(4);
    if items.len() != 2 { return -103; }
    if grown { if items.capacity() != 4 { return -104; } }
    else { if items.capacity() != 2 { return -105; } }
    let first = items.at(0);
    let a = first.value;
    let b = items.at(1).value;
    if first.tail != 17 || items.at(1).tail != 29 { return -106; }
    var observed: i64 = 0;
    items.pop() match {
        Option.Some(value) => { observed = value.value; }
        Option.None() => { return -107; }
    };
    if observed != b || items.len() != 1 { return -108; }
    items.pop() match {
        Option.Some(value) => { observed += value.value; }
        Option.None() => { return -109; }
    };
    if observed != a + b || items.len() != 0 { return -110; }
    if grown { return observed + 200; }
    return observed + 100;
}
