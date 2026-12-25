struct Parent { values:Vec<i32>, }
fn result()->i32 {
    let outer:Vec<Parent>=Vec.new();
    return i32(outer.len());
}
