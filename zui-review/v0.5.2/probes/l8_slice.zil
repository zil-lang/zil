fn sum(xs: [i64]^) -> i64 { xs[0] + xs[1] + xs[2] }
fn main() -> i32 { if sum([1, 2, 3][..]) == 6 { 0 } else { 1 } }
