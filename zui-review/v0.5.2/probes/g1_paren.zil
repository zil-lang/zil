struct @Ui {
    flag: bool,
    handlers: Vec<(dyn Fn^() -> ())@self>,
}
fn main() -> i32 {
    let u: Ui@ = Ui { flag: false, handlers: Vec.new() }@;
    let f = (() => { u.*.flag = !u.*.flag; })@u;
    let h: (dyn Fn^() -> ())@u = f;
    _ = u.*.handlers.reserve(1);
    _ = u.*.handlers.try_push(h);
    u.*.handlers.get(0) match {
        Option.Some(cb) => { cb.*(); },
        Option.None() => {}
    };
    if u.*.flag { return 0; }
    return 1;
}
