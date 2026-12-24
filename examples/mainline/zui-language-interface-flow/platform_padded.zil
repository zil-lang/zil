extern "C" fn putchar(value: i32) -> i32;
struct Marker { code: i32, }
impl Drop for Marker { fn drop(self~) { unsafe { putchar(self.code); } } }
struct Item { pad: u8, marker: Marker, wide: i64, tail: [u16; 3], }
fn make(code: i32) -> Item {
    return Item { pad: u8(7), marker: Marker { code: code }, wide: i64(code),
                  tail: [u16(11), u16(12), u16(13)] };
}
fn main() -> i32!() {
    let items: Vec<Item> = Vec.new();
    if !items.reserve(2) { return .err(()); }
    items.push(make(65));
    items.push(make(66));
    // Full insertion returns the entire element; discarded error drops C once.
    items.push(make(67));
    let item = items.at(1);
    if item.pad != u8(7) || item.wide != 66 || item.tail[2] != u16(13) { return 20; }
    if items.reserve(-1) { return 21; }
    if items.reserve(9223372036854775807) { return 22; }
    let grown = items.reserve(4);
    if items.len() != 2 { return 23; }
    if !grown && items.capacity() != 2 { return 24; }
    let after = items.at(1);
    if after.wide != 66 || after.tail[0] != u16(11) { return 25; }
    let last = items.pop()!;
    if last.wide != 66 { return 26; }
    return 0;
}
