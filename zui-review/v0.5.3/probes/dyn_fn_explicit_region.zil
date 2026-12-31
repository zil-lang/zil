struct Ui<@r> {
    n: i64,
    handlers: Vec<(dyn Fn^() -> ())@r>,
}
fn mount<@r>(u: Ui<@r>@r, delta: i64) {
    let h: (dyn Fn^() -> ())@r = (move () => { u.*.n += delta; })@r;
    u.*.handlers.push(h);
}
fn main() -> i32 {
    root: {
        let u: Ui<@root>@root = Ui { n: 0, handlers: Vec.new() }@root;
        mount(u, 3);
        mount(u, 7);
        u.*.handlers[1]();
        u.*.handlers[0]();
        if u.*.n != 10 { return 1; }
    }
    0
}
