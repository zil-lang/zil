struct @Ui { n: i64, handlers: Vec<(dyn Fn^() -> ())@self> }
fn main() -> i32 {
    let u: Ui@ = Ui { n: 0, handlers: Vec.new() }@;
    {
        let delta: i64 = 3;
        let h: (dyn Fn^() -> ())@u = (move () => { u.*.n += delta; })@u;
        u.*.handlers.push(h);
    }
    if u.*.handlers.len() != 1 || u.*.n != 0 { return 1; }
    let f = u.*.handlers[0];
    f();
    if u.*.n != 3 { return 2; }
    0
}
