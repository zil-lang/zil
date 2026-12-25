pub fn empty<T>() -> Vec<T> {
    return Vec.new();
}
pub fn reserve<T>(items: Vec<T>, capacity: i64) -> bool {
    return items.reserve(capacity);
}
pub fn push<T>(items: Vec<T>, item: T) -> ()!T {
    return items.push(item);
}
pub fn pop<T>(items: Vec<T>) -> T!() {
    return .err(items.pop());
}
pub fn len<T>(items: Vec<T>) -> i64 { return items.len(); }
pub fn relay<T>(items: Vec<T>) -> Vec<T> {
    return items;
}
pub fn clear<T>(items: Vec<T>) -> i64 {
    var count: i64 = 0;
    while items.len() > 0 { items.pop(); count += 1; }
    return count;
}
