extern "C" fn putchar(value:i32)->i32;
struct Mark {code:i32,}
impl Drop for Mark {fn drop(self~) {unsafe{putchar(self.code);}}}
pub trait Eq {fn same(self:Self^,other:Self^)->bool;}
pub trait Hash {fn hash(self:Self^)->i32;}
struct Item {mark:Mark, value:i32,}
impl Eq for Item {fn same(self:Self^,other:Self^)->bool{return self.value==other.value;}}
impl Hash for Item {fn hash(self:Self^)->i32{return self.value;}}
struct Entry<K,V> {key:K,value:V,}
struct Map<K:Eq+Hash,V>{entries:Vec<Entry<K,V>>,}
fn get<@a,K:Eq+Hash,V>(map:Map<K,V>^a,key:K^)->Option<V^a>{
    if map.entries.len()==0{return Option::<V^a>.None();}
    let entry=map.entries.at(0);
    if !entry.key.same(key) || entry.key.hash()!=key.hash(){return Option::<V^a>.None();}
    return Option::<V^a>.Some(entry.value^);
}
struct Wrapper<K:Eq+Hash,V>{map:Map<K,V>,}
fn forwarded<@b,K:Eq+Hash,V>(wrapper:Wrapper<K,V>^b,key:K^)->Option<V^b>{return get::<K,V>(wrapper.map^,key);}
fn main()->i32 {
    let entries:Vec<Entry<Item,Item>>=Vec.new();
    if !entries.reserve(1){return 1;}
    entries.push(Entry::<Item, Item>{key:Item{mark:Mark{code:65},value:7},value:Item{mark:Mark{code:66},value:42}});
    let map=Map::<Item,Item>{entries:entries};
    let wrapper=Wrapper::<Item,Item>{map:map};
    let key=Item{mark:Mark{code:81},value:7};
    forwarded(wrapper^,key^) match {Option.Some(value)=>{return value.value-42;},Option.None()=>{return 2;}};
}
