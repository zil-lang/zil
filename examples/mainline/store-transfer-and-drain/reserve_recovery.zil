import storage;
import work;

fn main() -> i32!() {
    let value = storage.empty();
    _ = work.fill(value, 2);
    if value.len() != 2 { return .err(()); }
    let before = value.capacity();
    let grown = value.reserve(6);
    if !grown && (value.len() != 2 || value.capacity() != before) { return .err(()); }
    if grown && value.capacity() != 6 { return .err(()); }
    return work.drain(value)! - 131;
}
