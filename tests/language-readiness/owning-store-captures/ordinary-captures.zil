struct Cell { n:u64, }
struct Parent { data:Vec<Cell>, }
fn make(n:u64)->Parent {
    let data:Vec<Cell>=Vec.new();
    data.reserve(1);
    data.push(Cell{n:n});
    return Parent{data:data};
}
fn read()->#Fn^()->u64 {
    let parent=make(18446744073709551610u64);
    return move()=>parent.data.at(0).n;
}
fn change()->#Fn~()->u64 {
    let parent=make(18446744073709551611u64);
    return move()=>{let item=parent.data.at_mut(0);item.n+=1u64;return item.n;};
}
fn relay(value:Parent)->Parent { return value; }
fn consume()->#Fn()->u64 {
    let parent=make(18446744073709551612u64);
    return move()=>{let complete=relay(parent);return complete.data.at(0).n;};
}
fn result()->u64 {
    let f=read();
    var g=change();
    let h=consume();
    if f()!=18446744073709551610u64 { return 1u64; }
    if g()!=18446744073709551612u64 { return 2u64; }
    return h();
}
