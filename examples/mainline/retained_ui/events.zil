pub enum Fault { Invalid(i32), Limit, Stop(i32), }
pub fn check(stop: bool) -> i32!Fault {
    if stop { return .err(Fault.Stop(0)); }
    return 0;
}
pub fn delta(code: i32) -> i32!Fault {
    if code == 43 { return 1; }
    if code == 45 { return -1; }
    if code == 61 { return 0; }
    return .err(Fault.Invalid(code));
}
