struct View<@a> { p: i64^a, }
fn make<@a>(p: i64^a) -> View<@a> {
    return View::<@a> { p: p };
}
fn read<@a>(v: View<@a>^) -> i64^a { return v.p; }
fn main() -> i32 {
    var n: i64 = 42;
    let v = make(n^);
    let q = read(v^);
    n=43;return i32(q.*);
}
