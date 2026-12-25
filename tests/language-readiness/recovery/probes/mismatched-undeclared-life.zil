fn select(left: i32^left, right: i32^right) -> i32^left { return right; }
fn main() -> i32 {
    let left = 3;
    let right = 4;
    return select(left^, right^).* - 4;
}
