import model;
import collection;
pub struct State<F> { items: Vec<model.Item>, callback: F, total: i32, }
pub fn make<F: Fn~() -> i32>(callback: F) -> State<F> {
    return State::<F> { items: collection.empty(), callback: callback, total: 0 };
}
pub fn run<F: Fn~() -> i32>(state: State<F>, count: i64) -> i32!() {
    var current = state;
    if !collection.reserve(current.items, count) { return .err(()); }
    var index: i64 = 0;
    while index < count {
        _ = collection.push(current.items, model.item(i32(index) + 65));
        index += 1;
    }
    let callback = current.callback~;
    index = 0;
    while index < count {
        let item = current.items.at_mut(index);
        let increment = callback();
        item.value += increment;
        current.total += increment;
        let again = callback();
        if item.value != 66 + 3 * i32(index) || again != 2 * i32(index) + 2 { return 10; }
        index += 1;
    }
    if current.total != i32(count * count) { return 11; }
    let old_capacity = current.items.capacity();
    let grown = collection.reserve(current.items, count + 2);
    if !grown && current.items.capacity() != old_capacity { return 12; }
    if collection.len(current.items) != count { return 13; }
    index = 0;
    while index < count {
        let item = current.items.at(index);
        if item.value != 66 + 3 * i32(index) { return 14; }
        index += 1;
    }
    return 0;
}
