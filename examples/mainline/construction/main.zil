import rules;
import data;
extern "C" fn putchar(code: i32) -> i32;
struct Ticket { code: i32, }
impl Drop for Ticket { fn drop(self~) { unsafe { putchar(self.code); } } }
struct Leaf { ticket: Ticket, value: data.Counter, }
struct Item { child: Leaf, }
fn main() -> i32 {
    let item = Item { child: Leaf { ticket: Ticket { code: 65 }, value: data.make(7) } };
    let callback = () => rules.read(item.child.value^);
    let value = callback() + callback();
    let moved = item;
    if value != 14 { return 1; }
    return 0;
}
