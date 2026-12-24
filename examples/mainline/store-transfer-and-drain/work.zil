import model;
import storage;

pub fn fill(value: Vec<model.Item>, count: i32) -> ()!model.Fault {
    if !value.reserve(2) { return .err(model.Fault.Memory); }
    var index: i32 = 0;
    while index < count {
        if value.len() == value.capacity() {
            if !value.reserve(value.capacity() + 2) { return .err(model.Fault.Memory); }
        }
        // Capacity was explicitly prepared. A failed item preparation leaves
        // every previously published element in the original prefix.
        _ = storage.append(value, model.make(65 + index)!);
        index += 1;
    }
    return ();
}

pub fn drain(value: Vec<model.Item>) -> i32!() {
    var sum: i32 = 0;
    while value.len() > 0 {
        let item = storage.tail(value)!;
        sum += model.checked_code(item)!;
    }
    return sum;
}
