pub fn empty<T>() -> Vec<T> {
    return Vec.new()
}
pub fn reserve<T>(items: Vec<T>, capacity: i64) -> bool {
    return items.reserve(capacity)
}
pub fn push<T>(items: Vec<T>, item: T) -> void!T {
    return items.push(item)
}
pub fn pop<T>(items: Vec<T>) -> T!void {
    return items.pop()
}
pub fn len<T>(items: Vec<T>) -> i64 { return items.len() }
pub fn capacity<T>(items: Vec<T>) -> i64 { return items.capacity() }
