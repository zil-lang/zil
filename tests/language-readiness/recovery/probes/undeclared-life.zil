fn identity(value: i32^missing) -> i32^missing { return value; }
fn main() -> i32 {
    let value = 7;
    return identity(value^).* - 7;
}
