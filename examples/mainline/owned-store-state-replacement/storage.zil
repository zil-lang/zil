import model;

pub struct Batch { items: Vec<model.Item>, }

pub fn prepare(count: i32, first: i32) -> Batch!() {
    let items: Vec<model.Item> = Vec.new();
    if count > 0 && !items.reserve(i64(count)) { return .err(()); }
    for index in 0..count {
        items.push(model.make(first + index)!);
    }
    if items.len() != i64(count) { return .err(()); }
    return Batch { items: items };
}

pub fn into_store(batch: Batch) -> Vec<model.Item> {
    return batch.items;
}

pub fn check_tail(items: Vec<model.Item>, expected: i32) -> i32!() {
    let tail = model.checked(items.pop()!)!;
    let code = tail.code;
    items.push(tail);
    if code != expected { return .err(()); }
    return 0;
}
