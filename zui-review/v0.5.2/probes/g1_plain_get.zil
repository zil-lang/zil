struct @Ui { handlers: Vec<i32> }
fn main() -> i32 {
    let u: Ui@ = Ui { handlers: Vec.new() }@;
    u.*.handlers.push(3);
    u.*.handlers.get(0) match {
        Option.Some(v) => { if v.* == 3 { return 0; } },
        Option.None() => {}
    };
    return 1;
}
