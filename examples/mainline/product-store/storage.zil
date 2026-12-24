import model;

pub fn empty()->Vec<model.Root> {
    return Vec.new();
}

pub fn pop(items:Vec<model.Root>)->model.Root!() {
    return .err(items.pop());
}
