struct @Ui { n: i32 }
fn main() -> i32 {
    let u: Ui@ = Ui { n: 3 }@;
    var handlers: Vec<Ui@u> = Vec.new();
    handlers.push(u);
    if handlers.len() != 1 { return 2; }
    handlers.get(0) match {
        Option.Some(cb) => { if cb.*.*.n == 3 {return 0;} },
        Option.None() => {}
    };
    return 1;
}
