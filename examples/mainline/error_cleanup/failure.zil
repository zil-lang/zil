import io;

pub enum Fault { Stop(i32), }
pub fn check(stage: i32, stop: i32) -> i32!Fault {
    if stage == stop { return .err(Fault.Stop(stop)); }
    return 0;
}
pub fn value(fail: bool) -> i32!Fault {
    io.emit(118);
    if fail { return .err(Fault.Stop(4)); }
    return 0;
}
