struct Parent { values:Vec<u64>, }
struct Pair { first:Parent, second:Parent, }
fn make(n:u64)->Parent {
    let values:Vec<u64>=Vec.new();
    values.reserve(1);
    values.push(n);
    return Parent{values:values};
}
fn result()->u64 {
    let first=make(18446744073709551610u64);
    let second=make(18446744073709551611u64);
    let pair=Pair{first:first,second:second};
    return pair.second.values.at(0).*;
}
