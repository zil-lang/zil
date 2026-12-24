struct Key{n:i32,}
struct Value{n:i32,}
struct Map<K:Copy,V:Copy>{keys:Vec<K>,values:Vec<V>,}
fn first<K:Copy,V:Copy>(map:Map<K,V>^)->K{return map.keys.at(0).*;}
fn update<K:Copy,V:Copy>(map:Map<K,V>~,value:K){
    let slot=map.keys.at_mut(0);
    slot.*=value;
}
fn main()->i32 {
    let keys:Vec<Key>=Vec.new();
    let values:Vec<Value>=Vec.new();
    keys.reserve(1);
    values.reserve(1);
    keys.push(Key{n:7});
    values.push(Value{n:8});
    var map=Map::<Key,Value>{keys:keys,values:values};
    let before=first::<Key,Value>(map^).n;
    update::<Key,Value>(map~,Key{n:11});
    return before+first::<Key,Value>(map^).n-18;
}
