import std.pod_hash_map;
struct Key { n:i32, }
struct Value { n:i32, }
fn record()->i32 {
    let equal=(a:Key,b:Key)=>a.n==b.n;
    let hash=(a:Key)=>i64(a.n);
    pod_hash_map.with_capacity::<Key,Value>(3) match {
        .err(_)=>{return 1;},
        .ok(created)=>{
            var map:pod_hash_map.PodHashMap<Key,Value>=created;
            pod_hash_map.insert(map~,Key{n:7},Value{n:12},equal^,hash^) match {.err(_)=>{return 2;},.ok(_)=>{}};
            pod_hash_map.at::<Key,Value>(map^,0) match {Option.None()=>{return 8;},Option.Some(pair)=>{if pair.key.n!=7 || pair.value.n!=12{return 9;}}};
            pod_hash_map.get(map^,Key{n:7},equal^,hash^) match {Option.None()=>{return 3;},Option.Some(value)=>{if value.n!=12{return 4;}}};
            pod_hash_map.remove(map~,Key{n:7},equal^,hash^) match {.err(_)=>{return 5;},.ok(old)=>{let found:Option<Value>=old;found match {Option.None()=>{return 6;},Option.Some(value)=>{if value.n!=12{return 7;}}}}};
            return i32(pod_hash_map.len::<Key,Value>(map^));
        }
    };
}
fn primitive()->i32 {
    let equal=(a:i64,b:i64)=>a==b;
    let hash=(a:i64)=>a;
    pod_hash_map.with_capacity::<i64,bool>(3) match {
        .err(_)=>{return 11;},
        .ok(created)=>{
            var map:pod_hash_map.PodHashMap<i64,bool>=created;
            pod_hash_map.insert(map~,1,true,equal^,hash^) match {.err(_)=>{return 12;},.ok(_)=>{}};
            pod_hash_map.insert(map~,8,false,equal^,hash^) match {.err(_)=>{return 13;},.ok(_)=>{}};
            pod_hash_map.insert(map~,-6,true,equal^,hash^) match {.err(_)=>{return 14;},.ok(_)=>{}};
            pod_hash_map.at::<i64,bool>(map^,1) match {Option.None()=>{return 29;},Option.Some(pair)=>{if pair.key!=8 || pair.value{return 30;}}};
            pod_hash_map.get(map^,8,equal^,hash^) match {Option.None()=>{return 15;},Option.Some(value)=>{if value{return 16;}}};
            pod_hash_map.insert(map~,15,true,equal^,hash^) match {.ok(_)=>{return 17;},.err(_)=>{}};
            pod_hash_map.remove(map~,8,equal^,hash^) match {.err(_)=>{return 18;},.ok(old)=>{let found:Option<bool>=old;found match {Option.None()=>{return 19;},Option.Some(value)=>{if value{return 20;}}}}};
            pod_hash_map.insert(map~,15,true,equal^,hash^) match {.err(_)=>{return 21;},.ok(_)=>{}};
            if pod_hash_map.len::<i64,bool>(map^)!=3 {return 22;}
            pod_hash_map.get(map^,1,equal^,hash^) match {Option.None()=>{return 23;},Option.Some(value)=>{if !value{return 24;}}};
            pod_hash_map.get(map^,-6,equal^,hash^) match {Option.None()=>{return 25;},Option.Some(value)=>{if !value{return 26;}}};
            pod_hash_map.get(map^,15,equal^,hash^) match {Option.None()=>{return 27;},Option.Some(value)=>{if !value{return 28;}}};
            return 0;
        }
    };
}
fn main()->i32 {let first=record();if first!=0{return first;}return primitive();}
