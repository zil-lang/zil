struct Leaf{n:i64,}
struct Holder<T> { items:Vec<T>, }
fn refill<T>(holder:Holder<T>~,next:Vec<T>) {
    holder.items=next;
}
fn main()->i32 {
    let original:Vec<Leaf>=Vec.new();
    if !original.reserve(1) {return 1;}
    original.push(Leaf{n:11});
    var holder=Holder::<Leaf>{items:original};
    let replacement:Vec<Leaf>=Vec.new();
    if !replacement.reserve(3) {return 2;}
    replacement.push(Leaf{n:22});
    replacement.push(Leaf{n:33});
    replacement.push(Leaf{n:44});
    refill(holder~,replacement);
    if holder.items.len()!=3 || holder.items.capacity()<3 {return 4;}
    let value=holder.items.at(0).*;
    let last=holder.items.at(2).*;
    return i32(value.n+last.n)-66;
}
