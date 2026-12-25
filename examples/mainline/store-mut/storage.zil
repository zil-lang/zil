import model;

pub fn empty() -> Vec<model.Item> { return Vec.new(); }

pub fn fill(storage: Vec<model.Item>, count: i32) -> ()!model.Fault {
    if !storage.reserve(i64(count)) { return .err(model.Fault.Memory); }
    var i: i32 = 0;
    while i < count {
        let item = model.make(65 + i)!;
        // Explicit reserve guarantees the complete element can be inserted.
        storage.push(item);
        i += 1;
    }
    return ();
}
