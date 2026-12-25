import std.store;
extern "C" fn putchar(value:i32)->i32;
struct Token { value:i32, }
impl Drop for Token {fn drop(self~) {unsafe{putchar(self.value);}}}
struct Item {token:Token,pub id:i32,}
fn item(id:i32)->Item{return Item{token:Token{value:65+id},id:id};}
fn main()->i32!Item {
    let items:Vec<Item>=store.new();
    if !store.reserve(items,6){return 91;}
    store.insert(items,0,item(0))!;store.push(items,item(1));store.push(items,item(2));
    store.insert(items,1,item(3))!;
    store.insert(items,0,item(4))!;
    store.insert(items,5,item(5))!;
    if store.len(items)!=6 || store.capacity(items)!=6 {return 92;}
    if items.at(0).id!=4 || items.at(1).id!=0 || items.at(2).id!=3 || items.at(3).id!=1 || items.at(4).id!=2 || items.at(5).id!=5 {return 93;}
    if store.truncate(items,-1) || store.truncate(items,7) || store.len(items)!=6 {return 94;}
    if !store.truncate(items,3) || store.len(items)!=3 {return 95;}
    return 0;
}
