import std.iter;
extern "C" fn putchar(value:i32)->i32;
struct Mark {code:i32,}
impl Drop for Mark {fn drop(self~){unsafe{putchar(self.code);}}}
struct Item {mark:Mark, value:i32,}
struct Total {mark:Mark, value:i32,}
fn main()->i32 {
    var values:Vec<Item>=Vec.new();
    if !values.reserve(2){return 1;}
    values.push(Item{mark:Mark{code:65},value:10});
    values.push(Item{mark:Mark{code:66},value:32});
    let cursor=iter.drain::<Item>(values);
    var calls:i32=0;
    var add=(previous:Total,item:Item)->Total=>{
        var next=previous;
        next.value+=item.value;
        calls+=1;
        return next;
    };
    let total=iter.fold_owned(cursor,Total{mark:Mark{code:90},value:0},add~);
    if calls!=2{return 2;}
    return total.value-42;
}
