struct Parent { values:Vec<u64>, }
fn make()->Parent {
    let values:Vec<u64>=Vec.new();
    values.reserve(1);
    values.push(18446744073709551610u64);
    return Parent{values:values};
}
fn result()->u64 {
    var parent=make();
    let alias=parent.values;
    parent.values=alias;
    return parent.values.at(0).*;
}
