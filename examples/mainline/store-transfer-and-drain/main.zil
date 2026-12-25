import storage;
import work;
extern "C" fn getchar() -> i32;

fn main() -> i32!() {
    var count: i32 = 0;
    unsafe { count = getchar() - 48; }
    if count < 0 || count > 9 { return .err(()); }
    let value = storage.empty();
    _ = work.fill(value, count);
    if value.len() != i64(count) { return .err(()); }
    let moved = storage.relay(value);
    let sum = work.drain(moved)!;
    return sum - (count * 65 + count * (count - 1) / 2);
}
