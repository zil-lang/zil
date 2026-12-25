struct Parent { values:Vec<u64>, }
fn make(n:u64)->Parent {
    let values:Vec<u64>=Vec.new();
    values.reserve(1);
    values.push(n);
    return Parent{values:values};
}
fn result()->u64 {
    var parent=make(18446744073709551610u64);
    let view=parent.values.at(0);
    parent=make(18446744073709551611u64);
    return view.*;
}
