struct Holder<@a> { pointer: i32~a, }

fn make<@a>(pointer: i32~a) -> Holder<@a> {
    return Holder::<@a> { pointer: pointer };
}

fn main() -> i32 {
    var number = 1;
    var holder = make(number~);
    var moved = holder;
    moved.pointer.* = 3;
    if number == 3 { return 0; }
    return 1;
}
