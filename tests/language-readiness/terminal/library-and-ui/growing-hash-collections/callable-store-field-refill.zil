struct Holder<T> { items:Vec<T>, }
fn refill<T:Copy,E:Fn^()->i64>(holder:Holder<T>~,value:T,observe:E^)->bool {
    observe();
    var next:Vec<T>=Vec.new();
    if !next.reserve(1) {return false;}
    next.push(value);
    holder.items=next;
    return true;
}
fn main()->i32 {
    var original:Vec<i64>=Vec.new();
    if !original.reserve(1) {return 1;}
    original.push(11);
    var holder=Holder::<i64>{items:original};
    let observe=()=>0;
    if !refill(holder~,22,observe^) {return 2;}
    return i32(holder.items.at(0).*)-22;
}
