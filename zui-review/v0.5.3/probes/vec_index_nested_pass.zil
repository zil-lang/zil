struct S { xs: Vec<i64> }
fn main() -> i32 {
    var v: Vec<S> = Vec.new();
    _ = v.reserve(1);
    _ = v.try_push(S { xs: Vec.new() });
    let n = v[0].xs.len();
    _ = v[0].xs.reserve(n + 1);
    _ = v[0].xs.try_push(7);
    v[0].xs.clear();
    if v[0].xs.len() == 0 { return 0; }
    return 1;
}
