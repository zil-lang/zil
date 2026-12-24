struct Holder<@a> { pointer: i32^a, }

fn read_copy<@a>(condition: bool, pointer: i32^a) -> i32 {
    var current = Holder::<@a> { pointer: pointer };
    if condition {
        let previous = move_out(current.pointer);
        current.pointer = previous;
    }
    var copied = current;
    return copied.pointer.*;
}

fn main() -> i32 {
    var number = 3;
    if read_copy(true, number^) + read_copy(false, number^) == 6 { return 0; }
    return 1;
}
