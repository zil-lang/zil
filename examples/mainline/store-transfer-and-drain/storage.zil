import model;

pub fn empty() -> Vec<model.Item> { return Vec.new(); }
pub fn relay(value: Vec<model.Item>) -> Vec<model.Item> { return value; }
pub fn append(value: Vec<model.Item>, item: model.Item) -> ()!model.Item { return value.push(item); }
pub fn tail(value: Vec<model.Item>) -> model.Item!() { return .err(value.pop()); }
