import std.iter;
extern "C" fn putchar(value:i32)->i32;
struct Mark {code:i32,}
impl Drop for Mark {fn drop(self~) {unsafe{putchar(self.code);}}}
struct Item {mark:Mark, value:i32,}
fn run()->i32!() {
    var values:Vec<Item>=Vec.new();
    if !values.reserve(2){return .err(());}
    values.push(Item{mark:Mark{code:65},value:10});
    values.push(Item{mark:Mark{code:66},value:32});
    let nested:Vec<iter.Drain<Item>>=Vec.new();
    if !nested.reserve(1){return .err(());}
    nested.push(iter.drain(values));
    var cursor=nested.pop()!;
    var total:i32=0;
    var visit=(item:Item)=>{total+=item.value;};
    iter.for_each_owned(cursor~,visit~);
    return total;
}
fn main()->i32 {
    run() match {.err(_)=>{return 1;},.ok(total)=>{return total-42;}};
}
