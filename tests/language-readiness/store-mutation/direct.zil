extern "C" fn putchar(value:i32)->i32;
struct Cell { value:i32, other:i32, }
fn bump(value:Cell~, amount:i32)->i32 { value.value+=amount; return value.value; }
fn relay(value:Cell~)->i32 { return bump(value,3); }
fn main()->i32 {
    var left:Vec<Cell>=Vec.new();
    var right:Vec<Cell>=Vec.new();
    if !left.reserve(3) || !right.reserve(2) { return 1; }
    left.push(Cell{value:40,other:7});
    right.push(Cell{value:70,other:9});
    let view=left.at_mut(0);
    view.value=41;
    if relay(view)!=44 || bump(view,2)!=46 || view.other!=7 { return 2; }
    let separate=right.at_mut(0);
    separate.value=71;
    if separate.value!=71 || view.value!=46 { return 3; }
    if !left.reserve(4) { return 4; }
    let reread=left.at(0);
    if reread.value!=46 || reread.other!=7 { return 5; }
    unsafe { putchar(77);putchar(85);putchar(84);putchar(10); }
    return 0;
}
