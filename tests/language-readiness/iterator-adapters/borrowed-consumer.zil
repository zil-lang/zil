import std.iter;
extern "C" fn putchar(value:i32)->i32;
struct Mark {code:i32,}
impl Drop for Mark {fn drop(self~){unsafe{putchar(self.code);}}}
struct Item {mark:Mark, value:i32,}
struct Cursor {values:Vec<Item>, index:i64,}
impl iter.LendingIterator for Cursor {
    type Item=Item;
    fn next<@a>(self:Self~a)->Option<Item^a> {
        if self.index>=self.values.len(){return Option::<Item^a>.None();}
        let index=self.index;
        self.index+=1;
        return Option::<Item^a>.Some(self.values.at(index));
    }
}
fn main()->i32 {
    var values:Vec<Item>=Vec.new();
    if !values.reserve(2){return 1;}
    values.push(Item{mark:Mark{code:65},value:10});
    values.push(Item{mark:Mark{code:66},value:32});
    var cursor=Cursor{values:values,index:0};
    var total:i32=0;
    var visit=(item:Item^)=>{total+=item.value;};
    iter.for_each_lent(cursor~,visit~);
    return total-42;
}
