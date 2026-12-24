struct Holder<@a> { pointer: i32~a, }
fn make<@a>(pointer: i32~a) -> Holder<@a> { return Holder::<@a> { pointer: pointer }; }

fn keep_two<@a>(first: Holder<@a>, second: Holder<@a>, pointer: i32~a) -> i32 {
    var left = first;
    var right = second;
    var count = 0;
    while count < 2 {
        var next = left;
        if count == 0 { left = next; } else { left = next; }
        count += 1;
    }
    left.pointer.* = 3;
    right.pointer.* = 4;
    return 0;
}

fn main() -> i32 {
    var one = 1;
    var two = 2;
    var shared = 0;
    var left = make(one~);
    var right = make(two~);
    keep_two(left, right, shared~);
    if one == 3 && two == 4 && shared == 0 { return 0; }
    return 1;
}
