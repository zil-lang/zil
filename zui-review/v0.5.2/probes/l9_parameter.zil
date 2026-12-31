fn greet(x: i64, y: i64 = 10) -> i64 { x + y }
fn main() -> i32 { if greet(1) == 11 { 0 } else { 1 } }
