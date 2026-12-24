struct Parent { values:Vec<u64>, }
fn make()->Parent {
    let values:Vec<u64>=Vec.new();
    values.reserve(1);
    values.push(18446744073709551610u64);
    return Parent{values:values};
}
fn relay(value:Parent)->Parent { return value; }
fn result()->u64 {
    let parent=make();
    let view=parent.values.at(0);
    let transferred=relay(parent);
    return view.*+u64(transferred.values.len());
}
