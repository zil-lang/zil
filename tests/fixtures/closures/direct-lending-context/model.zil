import protocol;
import library;
pub struct Item { data:Vec<u8>, value:i64, }
pub struct Cursor { items:Vec<Item>, index:i64, }
impl protocol.LendingIterator for Cursor {
 type Item=Item;
 fn next<@a>(self:Self~a)->Option<Item^a> {
  if self.index>=self.items.len() {return Option::<Item^a>.None();}
  let index=self.index;
  self.index+=1;
  return Option::<Item^a>.Some(self.items.at(index));
 }
}

fn byte(item:Item^)->u8 {return item.data.as_slice()[0];}

pub fn run()->i32 {
 let unrelated=()->i32=>1;
 let items:Vec<Item>=Vec.new();
 if !items.reserve(2) {return 1;}
 let first=Vec.new();
 if !first.reserve(1) || !first.push(65u8) {return 5;}
 items.push(Item{data:first,value:20});
 let second=Vec.new();
 if !second.reserve(1) || !second.push(66u8) {return 6;}
 items.push(Item{data:second,value:22});
 var cursor=Cursor{items:items,index:0};
 var total:i64=0;
 library.next(cursor~) match {Option.Some(value)=>{total+=value.value;if byte(value)!=65u8{return 7;}},Option.None()=>{return 2;}};
 library.next(cursor~) match {Option.Some(value)=>{total+=value.value;if byte(value)!=66u8{return 8;}},Option.None()=>{return 3;}};
 library.next(cursor~) match {Option.Some(value)=>{return 4;},Option.None()=>{}};
 return i32(total-42);
}
