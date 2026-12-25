fn read_after_write(read: i32^, write: i32~) -> i32 {
    write.* = 9;
    return read.*;
}
fn main() -> i32 {
    var value = 7;
    return read_after_write(value^, value~) - 9;
}
