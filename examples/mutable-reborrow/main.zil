fn bump(p: i32~) { p.* = p.* + 1; }
fn answer() -> i32 {
    var x = 40;
    bump(x~);
    let p = x~;
    let q = p.*~;
    q.* = q.* + 1;
    return x;
}
