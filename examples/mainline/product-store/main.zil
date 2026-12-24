import model;
import storage;
extern "C" fn getchar()->i32;

fn main()->i32!() {
    var mode:i32=0;
    unsafe { mode=getchar()-48; }
    if mode<0 || mode>3 { return 9; }
    let items=storage.empty();
    if !items.reserve(2) { return .err(()); }
    let first=model.make(65,2)!;
    items.push(first);
    if mode==0 { return 0; }
    let second=model.make(67,4)!;
    items.push(second);
    if mode==2 {
        let popped=storage.pop(items)!;
        return popped.tail-69;
    }
    if mode==3 {
        if !items.reserve(4) { return .err(()); }
    }
    return 0;
}
