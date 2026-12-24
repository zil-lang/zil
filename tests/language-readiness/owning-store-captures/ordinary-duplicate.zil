struct Parent { values:Vec<u64>, }
struct Pair { first:Parent, second:Parent, }
fn make()->Parent {
    let values:Vec<u64>=Vec.new();
    values.reserve(1);
    values.push(18446744073709551610u64);
    return Parent{values:values};
}
fn result()->u64 {
    let parent=make();
    let duplicated=Pair{first:parent,second:parent};
    return duplicated.first.values.at(0).*;
}
