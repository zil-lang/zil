import std.store;
struct Cell { n:u64, stamp:i32, }
struct Pair { left:Vec<u64>, right:Vec<Cell>, }
fn result()->u64 {
    let left:Vec<u64>=store.new();
    if !store.reserve(left,1) { return 101u64; }
    store.push(left,18446744073709551610u64);
    let right:Vec<Cell>=store.new();
    if !store.reserve(right,1) { return left.at(0).*; }
    store.push(right,Cell{n:18446744073709551611u64,stamp:7});
    let pair=Pair{left:left,right:right};
    if !store.reserve(pair.left,4) {
        if store.len(pair.left)!=1 || store.len(pair.right)!=1 { return 102u64; }
        if pair.right.at(0).stamp!=7 { return 103u64; }
        return pair.left.at(0).*;
    }
    if pair.right.at(0).n!=18446744073709551611u64 { return 104u64; }
    return pair.left.at(0).*+1u64;
}
