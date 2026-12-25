struct Holder<T> { items:Vec<T>, }
fn refill<T>(holder:Holder<T>~,next:Vec<T>,last:Vec<T>) {
    holder.items=next;
    holder.items=last;
}
fn main()->i32 {
    let original:Vec<i64>=Vec.new();
    if !original.reserve(1) {return 1;}
    original.push(11);
    var holder=Holder::<i64>{items:original};
    let replacement:Vec<i64>=Vec.new();
    if !replacement.reserve(1) {return 2;}
    replacement.push(22);
    let final_value:Vec<i64>=Vec.new();
    if !final_value.reserve(1) {return 3;}
    final_value.push(33);
    refill(holder~,replacement,final_value);
    return i32(holder.items.at(0).*)-33;
}
