struct @Ui {
    n: i64,
    handlers: Vec<(dyn Fn^() -> ())@self>,
}
fn mount<@r>(u: Ui@r, delta: i64) {
    let h: (dyn Fn^() -> ())@r = (move () => { u.*.n += delta; })@r;
    u.*.handlers.push(h);
}
fn main() -> i32 {
    let u: Ui@ = Ui { n: 0, handlers: Vec.new() }@;
    mount(u, 3);
    mount(u, 7);
    if u.*.handlers.len() != 2 || u.*.n != 0 { return 1; }
    let f = u.*.handlers[1];
    f();
    if u.*.n != 7 { return 2; }
    u.*.handlers[0]();
    if u.*.n != 10 { return 3; }
    0
}
