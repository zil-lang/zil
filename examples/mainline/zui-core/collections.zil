// Ordinary cross-module generic helpers, with no special Session knowledge.
pub fn reserve<T>(items: Vec<T>, capacity: i64) -> bool {
    return items.reserve(capacity)
}
pub fn push<T>(items: Vec<T>, value: T) -> void!T {
    return items.push(value)
}
