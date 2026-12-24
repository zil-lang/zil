struct Holder<@a> { pointer: i32~a, }

fn make<@a>(pointer: i32~a) -> Holder<@a> {
    return Holder::<@a> { pointer: pointer };
}

fn clone<@a>(holder: Holder<@a>^) -> Holder<@a> {
    return holder.*;
}

fn main() -> i32 {
    var number = 1;
    var holder = make(number~);
    var copy = clone(holder^);
    holder.pointer.* = 2;
    copy.pointer.* = 3;
    return 0;
}
