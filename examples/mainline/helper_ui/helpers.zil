import events;

pub fn sample_twice<F: Fn^() -> i32>(f: F^) -> i32 {
    f();
    return f();
}
pub fn update_twice<F: Fn~() -> i32>(f: F~) -> i32 {
    f();
    return f();
}
pub fn run_if<F: Fn() -> i32>(f: F, enabled: bool) -> i32 {
    if enabled { return f(); }
    return 0;
}
pub fn try_twice<F: Fn^() -> i32!events.Fault>(f: F^) -> i32!events.Fault {
    let first = f()!;
    return first + f()!;
}
pub fn try_twice_mut<F: Fn~() -> i32!events.Fault>(f: F~) -> i32!events.Fault {
    let first = f()!;
    return first + f()!;
}
