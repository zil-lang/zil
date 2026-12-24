import std.i64_hash_set;
fn main()->i32 {
    i64_hash_set.with_capacity(3) match {
        .err(_)=>{return 1;},
        .ok(created)=>{
            var set:i64_hash_set.I64HashSet=created;
            i64_hash_set.insert(set~,1) match {.err(_)=>{return 2;},.ok(added)=>{if !added{return 3;}}};
            i64_hash_set.insert(set~,8) match {.err(_)=>{return 4;},.ok(added)=>{if !added{return 5;}}};
            i64_hash_set.insert(set~,-6) match {.err(_)=>{return 6;},.ok(added)=>{if !added{return 7;}}};
            i64_hash_set.insert(set~,1) match {.err(_)=>{return 8;},.ok(added)=>{if added{return 9;}}};
            if !i64_hash_set.contains(set^,1)||!i64_hash_set.contains(set^,8)||!i64_hash_set.contains(set^,-6)||i64_hash_set.len(set^)!=3 {return 10;}
            i64_hash_set.key_at(set^,1) match {Option.None()=>{return 18;},Option.Some(key)=>{if key!=8{return 19;}}};
            i64_hash_set.insert(set~,15) match {.ok(_)=>{return 11;},.err(_)=>{}};
            i64_hash_set.remove(set~,8) match {.err(_)=>{return 12;},.ok(removed)=>{if !removed{return 13;}}};
            if i64_hash_set.contains(set^,8)||!i64_hash_set.contains(set^,1)||!i64_hash_set.contains(set^,-6) {return 14;}
            i64_hash_set.insert(set~,15) match {.err(_)=>{return 15;},.ok(added)=>{if !added{return 16;}}};
            if !i64_hash_set.contains(set^,15)||i64_hash_set.len(set^)!=3 {return 17;}
            i64_hash_set.key_at(set^,3) match {Option.None()=>{},Option.Some(_)=>{return 20;}};
            return 0;
        }
    };
}
