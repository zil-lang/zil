import std.iter
extern "C" fn putchar(value:i32)->i32;
struct Mark{code:i32}
impl Drop for Mark{fn drop(self~) {unsafe{putchar(self.code)}}}
struct Item{mark:Mark;value:i32}
struct Generate{mark:Mark;sent:bool}
impl iter.Iterator for Generate{
 type Item:=iter.Drain<Item>;
 fn next(self:Self~)->Option<iter.Drain<Item>>{
  if self.sent{return Option::<iter.Drain<Item>>.None()}
  self.sent=true
  var values:Vec<Item>=Vec.new()
  if !values.reserve(1){return Option::<iter.Drain<Item>>.None()}
  values.push(Item{mark:Mark{code:65},value:42})
  return Option::<iter.Drain<Item>>.Some(iter.drain(values))
 }
}
struct Keep{mark:Mark}
impl iter.Mapper<iter.Drain<Item>> for Keep{
 type Output:=iter.Drain<Item>;
 fn map(self:Self~,value:iter.Drain<Item>)->iter.Drain<Item>{return value}
}
fn main()->i32{
 var cursor=iter.map(Generate{mark:Mark{code:71},sent:false},Keep{mark:Mark{code:75}})
 var total:i32=0
 var take=(value:iter.Drain<Item>)=>{
  var current=value
  match current.next(){Option.Some(item)=>{total+=item.value},Option.None()=>{}}
 }
 iter.for_each_owned(cursor~,take~)
 return total-42
}
