struct Point { x: i32, y: i32, }
fn mark(log: i32~, n: i32) -> i32 {
    log.* = log.* * 10 + n;
    return n;
}
fn base(log: i32~) -> Point {
    mark(log, 1);
    return Point { x: 0, y: 0 };
}
fn main() -> i32 {
    var log = 0;
    let p = Point { ...base(log~), x: mark(log~, 2), y: mark(log~, 3) };
    return log;
}
