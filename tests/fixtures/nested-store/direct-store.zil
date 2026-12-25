extern "C" fn putchar(n: i32) -> i32;
struct Ticket { code: i32, }
impl Drop for Ticket { fn drop(self~) { unsafe { putchar(self.code); } } }
struct Item { ticket: Ticket, value: i32, }

fn main() -> i32 {
    var inner: Vec<Item> = Vec.new();
    if !inner.reserve(1) { return 1; }
    inner.push(Item { ticket: Ticket { code: 65 }, value: 42 });
    var outer: Vec<Vec<Item>> = Vec.new();
    if !outer.reserve(1) { return 2; }
    outer.push(inner);
    if !outer.reserve(2) { return 3; }
    outer.pop() match {
        Option.Some(moved) => {
            let item = moved.at(0);
            return item.value - 42;
        }
        Option.None() => { return 4; }
    };
}
