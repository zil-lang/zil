// Fixed-capacity open-addressed map for Copy, StoreElement keys and values.
// Caller-supplied hash and equality callbacks handle collisions, and negative
// i64 hash values are normalized before probing.
struct Entry<K:Copy,V:Copy> { key:K, value:V, }
pub struct PodHashMap<K:Copy,V:Copy> { entries:Vec<Entry<K,V>>, buckets:Vec<i64>, limit:i64, }
pub enum Error { Capacity, Allocation, Internal, }
struct Slot { found:bool, bucket:i64, entry:i64, }
fn locate<K:Copy,V:Copy,E:Fn^(K,K)->bool,H:Fn^(K)->i64>(map:PodHashMap<K,V>^,key:K,equals:E^,hash:H^)->Slot {
    let count=map.buckets.len();
    var at=hash(key)%count;
    if at<0 {at+=count;}
    var first:i64=-1;
    var seen:i64=0;
    while seen<count {
        let marker=bucket_at::<K,V>(map,at);
        if marker==0 {
            if first>=0 {return Slot{found:false,bucket:first,entry:-1};}
            return Slot{found:false,bucket:at,entry:-1};
        }
        if marker<0 {
            if first<0 {first=at;}
        } else {
            let item=map.entries.at(marker-1).*;
            if equals(key,item.key) {return Slot{found:true,bucket:at,entry:marker-1};}
        }
        at+=1;
        if at==count {at=0;}
        seen+=1;
    }
    if first>=0 {return Slot{found:false,bucket:first,entry:-1};}
    return Slot{found:false,bucket:-1,entry:-1};
}
fn bucket_at<K:Copy,V:Copy>(map:PodHashMap<K,V>^,index:i64)->i64 {return map.buckets.at(index).*;}
fn set_entry<K:Copy,V:Copy>(map:PodHashMap<K,V>~,index:i64,value:Entry<K,V>) {let slot=map.entries.at_mut(index);slot.*=value;}
fn set_bucket<K:Copy,V:Copy>(map:PodHashMap<K,V>~,index:i64,marker:i64) {let slot=map.buckets.at_mut(index);slot.*=marker;}
fn value_at<K:Copy,V:Copy>(map:PodHashMap<K,V>^,index:i64)->V {let entry=map.entries.at(index).*;return entry.value;}
pub fn with_capacity<K:Copy,V:Copy>(limit:i64)->PodHashMap<K,V>!Error {
    if limit<0 || limit>4611686018427387903 {return .err(Error.Capacity);}
    let entries:Vec<Entry<K,V>>=Vec.new();
    let buckets:Vec<i64>=Vec.new();
    let slots=limit*2+1;
    if !entries.reserve(limit) {return .err(Error.Allocation);}
    if !buckets.reserve(slots) {return .err(Error.Allocation);}
    var at:i64=0;
    while at<slots {
        buckets.push(0) match {
            .err(_)=>{return .err(Error.Internal);},
            .ok(_)=>{}
        };
        at+=1;
    }
    return PodHashMap::<K,V>{entries:entries,buckets:buckets,limit:limit};
}
pub fn len<K:Copy,V:Copy>(map:PodHashMap<K,V>^)->i64 {return map.entries.len();}
pub fn get<K:Copy,V:Copy,E:Fn^(K,K)->bool,H:Fn^(K)->i64>(map:PodHashMap<K,V>^,key:K,equals:E^,hash:H^)->Option<V> {
    let found=locate(map,key,equals,hash);
    if !found.found {return Option::<V>.None();}
    let entry=map.entries.at(found.entry).*;
    return Option::<V>.Some(entry.value);
}
pub fn insert<K:Copy,V:Copy,E:Fn^(K,K)->bool,H:Fn^(K)->i64>(map:PodHashMap<K,V>~,key:K,value:V,equals:E^,hash:H^)->Option<V>!Error {
    let found=locate(map,key,equals,hash);
    if found.found {
        let previous=value_at::<K,V>(map,found.entry);
        set_entry::<K,V>(map,found.entry,Entry::<K,V>{key:key,value:value});
        return Option::<V>.Some(previous);
    }
    if map.entries.len()>=map.limit || found.bucket<0 {return .err(Error.Capacity);}
    let at=map.entries.len();
    map.entries.push(Entry::<K, V>{key:key,value:value}) match {
        .err(_)=>{return .err(Error.Internal);},
        .ok(_)=>{}
    };
    set_bucket::<K,V>(map,found.bucket,at+1);
    return Option::<V>.None();
}
pub fn remove<K:Copy,V:Copy,E:Fn^(K,K)->bool,H:Fn^(K)->i64>(map:PodHashMap<K,V>~,key:K,equals:E^,hash:H^)->Option<V>!Error {
    let found=locate(map,key,equals,hash);
    if !found.found {return Option::<V>.None();}
    let length=map.entries.len();
    let old=value_at::<K,V>(map,found.entry);
    map.entries.pop() match {
        .err(_)=>{return .err(Error.Internal);},
        .ok(last)=>{
            set_bucket::<K,V>(map,found.bucket,-1);
            if found.entry<length-1 {
                set_entry::<K,V>(map,found.entry,last);
                var at:i64=0;
                while at<map.buckets.len() {
                    if bucket_at::<K,V>(map,at)==length {
                        set_bucket::<K,V>(map,at,found.entry+1);
                        break;
                    }
                    at+=1;
                }
                if at==map.buckets.len() {return .err(Error.Internal);}
            }
            return Option::<V>.Some(old);
        }
    };
}
struct Key{n:i32,}
struct Value{n:i32,}
fn main()->i32 {
 let equals=(a:Key,b:Key)=>a.n==b.n;
 let hash=(a:Key)=>i64(a.n);
 with_capacity::<Key,Value>(4) match {
 .err(_)=>{return 1;},
 .ok(created)=>{
  var map:PodHashMap<Key,Value>=created;
  insert(map~,Key{n:7},Value{n:12},equals^,hash^) match {.err(_)=>{return 2;},.ok(_)=>{}};
  get(map^,Key{n:7},equals^,hash^) match {Option.None()=>{return 3;},Option.Some(item)=>{if item.n!=12{return 4;}}};
  remove(map~,Key{n:7},equals^,hash^) match {.err(_)=>{return 5;},.ok(old)=>{let value:Option<Value>=old;value match {Option.None()=>{return 6;},Option.Some(item)=>{if item.n!=12{return 7;}}}}};
  return i32(len::<Key,Value>(map^));
 }
 };
}
