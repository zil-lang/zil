import model;

pub fn empty() -> Vec<model.Item> { return Vec.new(); }
pub fn relay(storage: Vec<model.Item>) -> Vec<model.Item> { return storage; }
pub fn insert(storage: Vec<model.Item>, item: model.Item) -> ()!model.Item { return storage.push(item); }
pub fn take_last(storage: Vec<model.Item>) -> model.Item!() { return .err(storage.pop()); }
