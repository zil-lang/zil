fn read()->#Fn^()->u64 {
    let data:Vec<u64>=Vec.new();
    data.reserve(1);
    data.push(18446744073709551610u64);
    return move()=>data.at(0).*;
}
fn change()->#Fn~()->u64 {
    let data:Vec<u64>=Vec.new();
    data.reserve(1);
    data.push(18446744073709551611u64);
    return move()=>{let value=data.at_mut(0);value.*+=1u64;return value.*;};
}
fn relay(data:Vec<u64>)->Vec<u64> { return data; }
fn consume()->#Fn()->u64 {
    let data:Vec<u64>=Vec.new();
    data.reserve(1);
    data.push(18446744073709551612u64);
    return move()=>{let owned=relay(data);return owned.at(0).*;};
}
fn result()->u64 {
    let f=read();
    var g=change();
    let h=consume();
    if f()!=18446744073709551610u64 { return 1u64; }
    if g()!=18446744073709551612u64 { return 2u64; }
    return h();
}
