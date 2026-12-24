struct Key{n:i32,}
trait Hash{fn hash(self:Self^)->i64;}
impl Hash for Key{fn hash()->i64{return i64(.n);}}
struct Value{flag:bool,}
struct Entry<K:Copy,V:Copy>{key:K,value:V,}
struct Map<K:Copy,V:Copy>{entries:Vec<Entry<K,V>>,buckets:Vec<i64>,}
fn collect<K:Copy,V:Copy>(key:K,value:V)->i64{
    let items:Vec<Entry<K,V>>=Vec.new();
    items.reserve(1);
    items.push(Entry::<K, V>{key:key,value:value}) match {
        .ok(_)=>{},.err(_)=>{return 99;}
    };
    return items.len();
}
fn equal_with<K:Copy+Hash,V:Copy,F:Fn^(K,K)->bool>(left:K,right:K,value:V,equals:F^)->bool{
    value;
    left.hash();
    return equals(left,right);
}
fn main()->i32{
    let entries:Vec<Entry<Key,Value>>=Vec.new();
    let buckets:Vec<i64>=Vec.new();
    let map=Map::<Key,Value>{entries:entries,buckets:buckets};
    let count=collect::<Key,Value>(Key{n:42},Value{flag:true});
    let eq=(a:Key,b:Key)=>a.n==b.n;
    if !equal_with(Key{n:7},Key{n:7},Value{flag:true},eq^){return 3;}
    return i32(count+map.entries.len())-1;
}
