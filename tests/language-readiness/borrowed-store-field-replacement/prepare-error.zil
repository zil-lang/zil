extern "C" fn putchar(value:i32)->i32;
fn tick(){unsafe{putchar(88);}}
enum Fault { Requested, }
struct Holder<T> { items:Vec<T>, }
fn fail()->i32!Fault {return .err(Fault.Requested());}
fn stage<T>(prepared:Vec<T>,n:i32)->Vec<T> {
    tick();
    return prepared;
}
fn refill<T>(holder:Holder<T>~,next:Vec<T>)->i32!Fault {
    (holder.*).items=stage(next,fail()!);
    return 0;
}
fn main()->i32 {
    let original:Vec<i64>=Vec.new();
    if !original.reserve(1) {return 1;}
    original.push(11);
    var holder=Holder::<i64>{items:original};
    let replacement:Vec<i64>=Vec.new();
    if !replacement.reserve(1) {return 2;}
    replacement.push(22);
    refill(holder~,replacement) match {
        .ok(_)=>{return 3;},
        .err(_)=>{
            if holder.items.len()!=1 {return 4;}
            return i32(holder.items.at(0).*)-11;
        }
    };
}
