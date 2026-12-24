import mutable_holder_api as holder;

fn main() -> i32 {
    var value: i64 = 40;
    var window = holder.make(value~);
    holder.increment(window~);
    holder.increment(window~);
    return i32(value);
}
