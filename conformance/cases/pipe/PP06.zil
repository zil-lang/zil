fn sum(p: (i32, i32)) -> i32 => p.0 + p.1;
fn main() -> i32 { return (2, 3) |> sum; }
