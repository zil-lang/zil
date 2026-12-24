import model;
import storage;

pub struct State { ticket: model.Ticket, children: Vec<model.Item>, pub revision: i32, }

pub fn make() -> State!() {
    let ticket = model.Ticket { code: 90 };
    let children = storage.into_store(storage.prepare(2, 65)!);
    return State { ticket: ticket, children: children, revision: 0 };
}

pub fn replace(input: State, count: i32) -> State!() {
    var current = input;
    current.children = storage.into_store(storage.prepare(count, 67)!);
    if current.children.len() != i64(count) { return .err(()); }
    if count > 0 { storage.check_tail(current.children, 66 + count)!; }
    current.revision = 1;
    return current;
}

pub fn relay(input: State) -> State { return input; }

pub fn take_then_error(input: State) -> i32!() {
    let taken = input.children;
    return .err(());
}

pub fn reserve_recovery(input: State) -> i32!() {
    let capacity = input.children.capacity();
    let grown = input.children.reserve(8);
    if !grown && input.children.capacity() != capacity { return .err(()); }
    if input.children.len() != 2 { return .err(()); }
    storage.check_tail(input.children, 66)!;
    if input.children.len() != 2 { return .err(()); }
    return 0;
}
