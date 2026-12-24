struct Holder<@a> { pointer: i32~a, }
fn peek(pointer: i32~) -> i32 { return pointer.*; }

fn work<@a>(pointer: i32~a) {
    peek(pointer);
    peek(pointer);
    var borrowed = Holder::<@a> { pointer: pointer.*~ };
    borrowed.pointer.* += 1;
    pointer.* += 1;
    var count = 0;
    while count < 2 {
        var transient = Holder::<@a> { pointer: pointer.*~ };
        transient.pointer.* += 1;
        count += 1;
    }
    var moved = Holder::<@a> { pointer: pointer };
    moved.pointer.* += 1;
}

fn main() -> i32 {
    var number = 0;
    work(number~);
    if number == 5 { return 0; }
    return 1;
}
