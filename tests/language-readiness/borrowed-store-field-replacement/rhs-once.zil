extern "C" fn putchar(value:i32)->i32;
fn tick(){unsafe{putchar(88);}}
struct Holder<T> { items:Vec<T>, }
fn forward<T>(value:Vec<T>)->Vec<T> {
    tick();
    return value;
}
fn refill<T>(holder:Holder<T>~,next:Vec<T>) {
    (holder.*).items=forward(next);
}
fn main()->i32 {
    let original:Vec<i64>=Vec.new();
    if !original.reserve(1) {return 1;}
    original.push(11);
    var holder=Holder::<i64>{items:original};
    let replacement:Vec<i64>=Vec.new();
    if !replacement.reserve(1) {return 2;}
    replacement.push(22);
    refill(holder~,replacement);
    return i32(holder.items.at(0).*)-22;
}
