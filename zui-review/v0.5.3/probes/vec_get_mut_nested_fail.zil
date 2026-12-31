struct S { xs: Vec<i64> }
fn main() -> i32 {
    var v: Vec<S> = Vec.new();
    _ = v.reserve(1);
    _ = v.try_push(S { xs: Vec.new() });
    v.get_mut(0) match {
        Option.Some(sc) => {
            let n = sc.*.xs.len();
            _ = sc.*.xs.reserve(n + 1);
            _ = sc.*.xs.try_push(7);
        }
        Option.None() => {}
    };
    0
}
