extern "C" fn putchar(value: i32) -> i32;
struct Cell { value: i32, stamp: u64, }

fn main() -> i32 {
    var left: Vec<Cell> = Vec.new();
    var right: Vec<Cell> = Vec.new();
    if !left.reserve(3) || !right.reserve(1) { return 1; }
    left.push(Cell { value: 41, stamp: 18446744073709551615u64 });
    let view = left.at(0);
    if view.value != 41 || view.stamp != 18446744073709551615u64 { return 2; }
    // The actual view's last use precedes all three operations on its root.
    if !left.reserve(4) { return 3; }
    left.push(Cell { value: 42, stamp: 9u64 });
    left.pop() match {
        Option.Some(value) => { if value.value != 42 || value.stamp != 9u64 { return 4; } }
        Option.None() => { return 5; }
    };
    let live = left.at(0);
    // Keep this window live while all three operations target another root.
    if !right.reserve(3) { return 6; }
    right.push(Cell { value: 43, stamp: 10u64 });
    right.pop() match {
        Option.Some(value) => { if value.value != 43 || value.stamp != 10u64 { return 7; } }
        Option.None() => { return 8; }
    };
    if live.value != 41 || live.stamp != 18446744073709551615u64 { return 9; }
    var ordinary = Cell { value: 1, stamp: 2u64 };
    let mutable = ordinary~;
    mutable.value = 3;
    if ordinary.value != 3 { return 10; }
    unsafe { putchar(86); putchar(73); putchar(69); putchar(87); putchar(10); }
    return 0;
}
