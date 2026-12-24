struct Holder<@a> { pointer: i32~a, }
fn make<@a>(pointer: i32~a) -> Holder<@a> { return Holder::<@a> { pointer: pointer }; }
fn move_both<@a>(condition: bool, holder: Holder<@a>) -> Holder<@a> {
 var current = holder;
 if condition {
  var moved = current;
  current = moved;
 } else {
  var moved = current;
  current = moved;
 }
 return current;
}
fn main() -> i32 {
 var n = 1;
 var h = make(n~);
 var result = move_both(true, h);
 result.pointer.* = 4;
 if n == 4 { return 0; }
 return 1;
}
