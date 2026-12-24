struct Marker { n:i64, }
struct Holder<T> { items:Vec<T>, marker:Marker, }
fn replace<T>(holder:Holder<T>~,next:Vec<T>) {
    holder.items=next;
    holder.marker=Marker{n:99};
}
fn refill<T:Copy,E:Fn^()->i64>(holder:Holder<T>~,value:T,observe:E^)->bool {
    observe();
    let next:Vec<T>=Vec.new();
    if !next.reserve(1) {return false;}
    next.push(value);
    replace(holder,next);
    observe();
    return true;
}
fn forward<T:Copy,E:Fn^()->i64>(holder:Holder<T>~,value:T,observe:E^)->bool {
    return refill(holder,value,observe);
}
fn main()->i32 {
    let original:Vec<i64>=Vec.new();
    if !original.reserve(1) {return 1;}
    original.push(11);
    var holder=Holder::<i64>{items:original,marker:Marker{n:11}};
    let separate:Vec<i64>=Vec.new();
    if !separate.reserve(1) {return 2;}
    separate.push(77);
    var other=Holder::<i64>{items:separate,marker:Marker{n:77}};
    let old=holder.items;
    if old.len()!=1 {return 3;}
    let observed=other.marker;
    let observe=()=>observed.n;
    if !forward(holder~,22,observe^) {return 4;}
    return i32(holder.items.at(0).*)-22;
}
