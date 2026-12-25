extern "C" fn putchar(n: i32) -> i32;
struct Ticket { code: i32, }
impl Drop for Ticket { fn drop(self~) { unsafe { putchar(self.code); } } }
struct Leaf { ticket: Ticket, value: i32, }
struct Item { first: Leaf, second: Leaf, tag: i32, }
fn make() -> #Fn^() -> i32 {
    let items: Vec<Item> = Vec.new();
    items.reserve(2);
    items.push(Item { first: Leaf { ticket: Ticket { code: 65 }, value: 7 }, second: Leaf { ticket: Ticket { code: 66 }, value: 9 }, tag: 3 });
    return move () => { return i32(items.len()); };
}
fn main() -> i32 { let callback = make(); return callback() - 1; }
