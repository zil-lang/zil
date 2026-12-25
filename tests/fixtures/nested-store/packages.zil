extern "C" fn putchar(n:i32)->i32;
struct Ticket{code:i32,}
impl Drop for Ticket{fn drop(self~){unsafe{putchar(self.code);}}}
struct Item{ticket:Ticket,value:i32,}
struct Row{inner:Vec<Item>,mark:Ticket,}
fn main()->i32{
 var inner:Vec<Item>=Vec.new();
 if !inner.reserve(1){return 1;}
 inner.push(Item{ticket:Ticket{code:65},value:42});
 var outer:Vec<Row>=Vec.new();
 if !outer.reserve(1){return 2;}
 outer.push(Row{inner:inner,mark:Ticket{code:82}});
 var total:i32=0;
 if true {let row=outer.at(0);let item=row.inner.at(0);total=item.value;}
 if true {let row=outer.at_mut(0);if !row.inner.reserve(2){return 3;}}
 if !outer.reserve(2){return 4;}
 outer.pop() match {Option.Some(row)=>{let item=row.inner.at(0);if item.value!=42{return 5;}},Option.None()=>{return 6;}};
 return total-42;
}
