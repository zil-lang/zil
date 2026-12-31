struct Opts { y: i64 = 10 }
fn greet(x: i64, opts: Opts) -> i64 { x + opts.y }
fn main() -> i32 { if greet(1, .{}) == 11 { 0 } else { 1 } }
