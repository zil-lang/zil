struct Holder<@a> { pointer: i32~a, }
fn make<@a>(pointer: i32~a) -> Holder<@a> { return Holder::<@a> { pointer: pointer }; }
fn partial<@a>(condition: bool, holder: Holder<@a>) -> Holder<@a> {
 var current = holder;
 if condition {
  var moved = current;
  moved.pointer.* = 4;
 } else {
  var keep = 0;
 }
 return current;
}
fn main() -> i32 {
 var n = 1;
 var h = make(n~);
 var result = partial(true, h);
 result.pointer.* = 4;
 return 0;
}
