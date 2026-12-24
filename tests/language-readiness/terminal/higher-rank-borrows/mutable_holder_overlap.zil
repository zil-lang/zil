import mutable_holder_api as holder;

fn main() -> i32 {
    var value: i64 = 40;
    var window = holder.make(value~);
    let conflict = value~;
    holder.increment(window~);
    conflict.* = 7;
    return i32(value);
}
