import std.store;

struct Cell { n:u64, tag:i32, }
struct Pair { numbers:Vec<u64>, records:Vec<Cell>, stamp:i32, }
struct Root { child:Pair, serial:i32, }

fn numbers(n:u64)->Vec<u64> {
    let values:Vec<u64>=store.new();
    if !store.reserve(values,1) { return values; }
    store.push(values,n);
    return values;
}
fn records(n:u64)->Vec<Cell> {
    let values:Vec<Cell>=store.new();
    if !store.reserve(values,1) { return values; }
    store.push(values,Cell{n:n,tag:7});
    return values;
}
fn make(n:u64)->Root {
    return Root{child:Pair{numbers:numbers(n),records:records(n+1u64),stamp:9},serial:11};
}
fn relay(value:Root)->Root { return value; }
fn checked(value:Root)->Root {
    var root=value;
    var pair=root.child;
    let numbers=pair.numbers;
    pair.numbers=numbers;
    root.child=pair;
    return root;
}
fn replace(target:Root~,n:u64) { target.*=make(n); }
fn result()->u64 {
    var root=checked(relay(make(18446744073709551610u64)));
    let initial_pair=root.child;
    let before=initial_pair.numbers.at(0);
    if before.*!=18446744073709551610u64 { return 1u64; }
    root.child=initial_pair;
    replace(root~,18446744073709551612u64);
    let serial=root.serial;
    let pair=root.child;
    let scalar=pair.numbers.at(0);
    let record=pair.records.at(0);
    if pair.stamp!=9 || serial!=11 || record.tag!=7 || record.n!=18446744073709551613u64 { return 2u64; }
    return scalar.*;
}
