fn identity<@a>(value: i32^a) -> i32^a { return value; }
fn main() -> i32 {
    let value = 7;
    return identity(value^).* - 7;
}
