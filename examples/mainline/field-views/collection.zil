import model;

pub fn empty() -> Vec<model.Item> { return model.empty(); }
pub fn reserve(items: Vec<model.Item>, capacity: i64) -> bool => items.reserve(capacity);
pub fn append(items: Vec<model.Item>, code: i32) { items.push(model.item(code)); }
