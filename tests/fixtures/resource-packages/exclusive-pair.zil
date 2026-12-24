struct Pair<@a> { first: i32~a, second: i32~a, }
fn make<@a>(first: i32~a, second: i32~a) -> Pair<@a> {
 return Pair::<@a> { first: first, second: second };
}
fn main() -> i32 {
 var one = 1;
 var two = 2;
 var pair = make(one~, two~);
 pair.first.* = 3;
 pair.second.* = 4;
 if one == 3 && two == 4 { return 0; }
 return 1;
}
