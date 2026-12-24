struct Holder<@a> { pointer: i32~a, }
fn make<@a>(pointer: i32~a) -> Holder<@a> { return Holder::<@a> { pointer: pointer }; }
fn main() -> i32 {
 var n = 1;
 var holder = make(n~);
 var moved = holder;
 holder.pointer.* = 2;
 moved.pointer.* = 3;
 return 0;
}
