import model;
import collection;

pub struct State<F> { items: Vec<model.Item>, callback: F, }

pub fn make<F: Fn~() -> i32>(callback: F) -> State<F> {
    return State::<F> { items: collection.empty(), callback: callback };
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
    let first = callback();
    let second = callback();
    if first != 1 || second != 2 { return 8; }
    return i32(collection.len(current.items)) - i32(count);
}
