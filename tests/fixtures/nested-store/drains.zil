import std.iter;
extern "C" fn putchar(n: i32) -> i32;
struct Ticket { code: i32, }
impl Drop for Ticket { fn drop(self~) { trust { putchar(self.code); } } }
struct Item { ticket: Ticket, value: i32, }

fn main() -> i32 {
    var first: Vec<Item> = Vec.new();
    var second: Vec<Item> = Vec.new();
    if !first.reserve(1) || !second.reserve(1) { return 1; }
    first.push(Item { ticket: Ticket { code: 65 }, value: 20 });
    second.push(Item { ticket: Ticket { code: 66 }, value: 22 });
    var outer: Vec<iter.Drain<Item>> = Vec.new();
    if !outer.reserve(2) { return 2; }
    outer.push(iter.drain(first));
    outer.push(iter.drain(second));
    var total: i32 = 0;
    if true {
        let current = outer.at_mut(0);
        current.next() match {
            Option.Some(item) => { total += item.value; }
            Option.None() => { return 3; }
        };
    }
    if !outer.reserve(4) { return 4; }
    outer.pop() match {
        Option.Some(current) => {
            var moved = current;
            moved.next() match {
                Option.Some(item) => { total += item.value; }
                Option.None() => { return 5; }
            };
        }
        Option.None() => { return 6; }
    };
    return total - 42;
}
