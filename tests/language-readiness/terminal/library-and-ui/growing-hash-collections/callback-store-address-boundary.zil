struct Holder<T> { items:Vec<T>, }
fn replace<T>(holder:Holder<T>~,next:Vec<T>) { holder.items=next; }
fn invoke<F:Fn~()->()>(action:F~) { action(); }
fn forward<F:Fn~()->()>(action:F~) { invoke(action); }
fn main()->i32 {
    let original:Vec<i64>=Vec.new();
    if !original.reserve(1) {return 1;}
    original.push(11);
    var holder=Holder::<i64>{items:original};
    let old=holder.items;
    if old.len()!=1 {return 2;}
    let target=holder~;
    var action=()=>{
        let next:Vec<i64>=Vec.new();
        if next.reserve(1) {
            next.push(22);
            replace(target,next)
        }
    };
    forward(action~);
    return i32(holder.items.at(0).*)-22;
}
