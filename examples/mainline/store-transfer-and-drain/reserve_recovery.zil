import storage
import work

fn main() -> i32!void {
    let value = storage.empty()
    work.fill(value, 2)
    if value.len() != 2 { return () }
    let before = value.capacity()
    let grown = value.reserve(6)
    if !grown && (value.len() != 2 || value.capacity() != before) { return () }
    if grown && value.capacity() != 6 { return () }
    return work.drain(value)! - 131
}
