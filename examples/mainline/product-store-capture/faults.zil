extern "C" fn putchar(n: i32) -> i32;
struct Ticket { code: i32, }
impl Drop for Ticket { fn drop(self~) { unsafe { putchar(self.code); } } }
struct Leaf { ticket: Ticket, bytes: Vec<u8>, value: i32, }
struct Item { first: Leaf, second: Leaf, tag: i32, }
fn main() -> i32!() {
    let items: Vec<Item> = Vec.new();
    if !items.reserve(1) { return .err(()); }
    let aa = Ticket { code: 65 };
    let a = Vec.new();
    if !a.reserve(7) { return .err(()); }
    let bb = Ticket { code: 66 };
    let b = Vec.new();
    if !b.reserve(11) { return .err(()); }
    items.push(Item { first: Leaf { ticket: aa, bytes: a, value: 7 }, second: Leaf { ticket: bb, bytes: b, value: 9 }, tag: 3 });
    var callback = move () => {
        if !items.reserve(2) { return 1; }
        return 0;
    };
    return callback();
}
