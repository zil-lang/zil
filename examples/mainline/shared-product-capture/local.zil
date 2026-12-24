extern "C" fn putchar(code: i32) -> i32;
struct Ticket { code: i32, }
impl Drop for Ticket { fn drop(self~) { unsafe { putchar(self.code); } } }
struct Leaf { ticket: Ticket, value: i32, }
struct Item { child: Leaf, tag: i32, }
fn main() -> i32 {
    let item = Item { child: Leaf { ticket: Ticket { code: 65 }, value: 7 }, tag: 3 };
    let view = item^;
    let callback = () => { return view.child.value + view.tag; };
    let value = callback();
    let moved = item;
    return value - 10;
}
