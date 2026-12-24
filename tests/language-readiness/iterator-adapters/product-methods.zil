extern "C" fn putchar(value:i32)->i32;
struct Mark {code:i32,}
impl Drop for Mark {fn drop(self~) {unsafe{putchar(self.code);}}}
struct Item {mark:Mark, value:i32,}
trait Iterator {type Item;fn next(self:Self~)->Self.Item!();}
struct Drain<T>{items:Vec<T>,}
impl<T> Iterator for Drain<T>{
    type Item=T;
    fn next(self:Self~)->T!(){return .err(self.items.pop());}
}
fn drain<T>(items:Vec<T>)->Drain<T>{return Drain::<T>{items:items};}
fn advance<I:Iterator>(cursor:I~)->I.Item!(){return cursor.next();}
fn consume<T>(value:T){}
fn main()->i32{
    let values:Vec<Item>=Vec.new();
    if !values.reserve(2){return 1;}
    values.push(Item{mark:Mark{code:65},value:10});
    values.push(Item{mark:Mark{code:66},value:32});
    var cursor=drain::<Item>(values);
    advance(cursor~) match {
        .ok(value)=>{if value.value!=32{return 2;};consume(value)},
        .err(exhausted)=>{return 3;}
    };
    return 0;
}
