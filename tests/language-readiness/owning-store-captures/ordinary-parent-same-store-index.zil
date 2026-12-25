struct Parent { values:Vec<u64>, }
fn result()->u64 {
    let values:Vec<u64>=Vec.new();
    values.reserve(2);
    values.push(18446744073709551610u64);
    values.push(3u64);
    let parent=Parent{values:values};
    let first=parent.values.at_mut(0);
    let second=parent.values.at_mut(1);
    second.*=4u64;
    return first.*+second.*;
}
