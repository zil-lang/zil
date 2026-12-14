import model

pub fn fill(items: Vec<model.Item>, count: i32, start: i32) -> bool {
    if !items.reserve(i64(count)) { return false }
    var index = 0
    while index < count {
        items.push(model.item(start + index))
        index += 1
    }
    return items.len() == i64(count)
}

pub fn read(item: model.Item^) -> i32 { return item.code }
pub fn sum(items: Vec<model.Item>) -> i32 {
    var index: i64 = 0
    var total = 0
    while index < items.len() {
        let item = items.at(index)
        total += read(item)
        index += 1
    }
    return total
}

// Concrete helpers keep the current parametric checker contract explicit.
pub fn empty() -> Vec<model.Item> { return Vec.new() }

pub fn grow(items: Vec<model.Item>, capacity: i64) -> bool {
    let old_len = items.len()
    let old_capacity = items.capacity()
    let old_sum = sum(items)
    let grown = items.reserve(capacity)
    if items.len() != old_len { return false }
    if !grown && items.capacity() != old_capacity { return false }
    return sum(items) == old_sum
}
