import std.iter;
extern "C" fn putchar(value:i32)->i32;
struct Mark {code:i32,}
impl Drop for Mark {fn drop(self~) {unsafe{putchar(self.code);}}}
struct Item {mark:Mark, value:i32,}
fn main()->i32 {
    var values:Vec<Item>=Vec.new();
    if !values.reserve(2){return 1;}
    values.push(Item{mark:Mark{code:65},value:10});
    values.push(Item{mark:Mark{code:66},value:32});
    var cursor=iter.drain::<Item>(values);
    var total:i32=0;
    var visit=(item:Item)=>{total+=item.value;};
    iter.for_each_owned(cursor~,visit~);
    return total-42;
}
