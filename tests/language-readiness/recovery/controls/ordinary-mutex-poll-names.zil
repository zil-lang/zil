struct Mutex { value: i32, }
fn poll(value: Mutex~) { value.value += 1; }
fn main() -> i32 {
    var value = Mutex { value: 6 };
    poll(value~);
    return value.value - 7;
}
