struct Holder<@a> { pointer: i32~a, }

fn peek(pointer: i32~) -> i32 { return pointer.*; }

fn use_two<@a>(first: i32~a, second: i32~a) -> i32 {
    var left = Holder::<@a> { pointer: first };
    var right = Holder::<@a> { pointer: second };
    left.pointer.* = 3;
    right.pointer.* = 4;
    return 0;
}

fn main() -> i32 {
    var one = 1;
    var two = 2;
    use_two(one~, two~);
    if one == 3 && two == 4 { return 0; }
    return 1;
}
