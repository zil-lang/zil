extern "C" fn putchar(n: i32) -> i32;
struct Ticket { code: i32, }
impl Drop for Ticket { fn drop(self~) { unsafe { putchar(self.code); } } }

fn main() -> i32 {
    var outer: Vec<Ticket> = Vec.new();
    if !outer.reserve(2) { return 1; }
    let first = Ticket { code: 65 };
    outer.push(first);
    outer.push(Ticket { code: 66 });
    if !outer.reserve(4) { return 2; }
    outer.pop() match {
        Option.Some(moved) => { let item = moved; }
        Option.None() => { return 3; }
    };
    return 0;
}
