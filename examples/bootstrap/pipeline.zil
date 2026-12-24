fn inc(x: i32) -> i32 => x + 1;
fn twice(x: i32) -> i32 => x * 2;
fn main() -> i32 {
    return 20 |> inc |> twice;
}
