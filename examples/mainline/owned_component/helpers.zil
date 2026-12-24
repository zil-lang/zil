import events;
pub fn apply<F: Fn~(i32) -> i32!events.Fault>(f: F~, command: i32) -> i32!events.Fault {
    return f(command);
}
