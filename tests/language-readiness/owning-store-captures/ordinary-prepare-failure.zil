struct Cell { n:u64, }
struct Pair { left:Vec<u64>, right:Vec<Cell>, }
enum Fault { Bad, }
fn fail()->u64!Fault { return Fault.Bad(); }
fn make_left(n:u64)->Vec<u64> {
    let values:Vec<u64>=Vec.new();
    values.reserve(1);
    values.push(n);
    return values;
}
fn make_right(n:u64)->Vec<Cell> {
    let values:Vec<Cell>=Vec.new();
    values.reserve(1);
    values.push(Cell{n:n});
    return values;
}
fn stage(prepared:Vec<Cell>,n:u64)->Vec<Cell> {
    return prepared;
}
fn replace(target:Pair~)->u64!Fault {
    target.right=stage(make_right(18446744073709551613u64),fail()!);
    return 0u64;
}
fn result()->u64 {
    var pair=Pair{left:make_left(18446744073709551610u64),right:make_right(18446744073709551612u64)};
    replace(pair~) match {
        .ok(_)=>{return 1u64;},
        .err(_)=>{
            if pair.left.at(0).*!=18446744073709551610u64 { return 2u64; }
            return pair.right.at(0).n;
        }
    };
}
