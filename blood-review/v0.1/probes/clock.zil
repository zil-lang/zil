trait Clock {
    fn now(self: Self^) -> i32;
}
struct Fixed { tick: i32, }
impl Clock for Fixed {
    fn now(self: Self^) -> i32 { return self.tick; }
}
struct Local { epoch: i32, }
impl Clock for Local {
    fn now(self: Self^) -> i32 { return self.epoch + 1; }
}
fn expired<C: Clock>(clock: C^, limit: i32) -> bool {
    return clock.now() >= limit;
}
fn main() -> i32 {
    let before = Fixed { tick: 9 };
    let after = Local { epoch: 9 };
    if expired(before^, 10) || !expired(after^, 10) { return 1; }
    return 0;
}
