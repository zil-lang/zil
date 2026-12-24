import std.i64_hash_map;
fn put(map:i64_hash_map.I64HashMap~,key:i64,value:i64,previous:i64)->i32 {
    i64_hash_map.insert(map,key,value) match {
        .err(_)=>{return 1;},
        .ok(old)=>{
            let prior:Option<i64>=old;
            prior match {
                Option.None()=>{if previous!=-1 {return 2;}},
                Option.Some(found)=>{if found!=previous {return 3;}}
            }
        }
    };
    return 0;
}
fn read(map:i64_hash_map.I64HashMap^,key:i64)->i64 {
    i64_hash_map.get(map,key) match {
        Option.None()=>{return -1;},
        Option.Some(value)=>{return value;}
    };
}
fn erase(map:i64_hash_map.I64HashMap~,key:i64,expected:i64)->i32 {
    i64_hash_map.remove(map,key) match {
        .err(_)=>{return 1;},
        .ok(old)=>{
            let prior:Option<i64>=old;
            prior match {
                Option.None()=>{if expected!=-1 {return 2;}},
                Option.Some(value)=>{if value!=expected {return 3;}}
            }
        }
    };
    return 0;
}
fn main()->i32 {
    i64_hash_map.with_capacity(4) match {
        .err(_)=>{return 1;},
        .ok(value)=>{
            var map:i64_hash_map.I64HashMap=value;
            if put(map~,1,11,-1)!=0 {return 2;}
            if put(map~,10,20,-1)!=0 {return 3;}
            if put(map~,19,30,-1)!=0 {return 4;}
            if put(map~,-8,40,-1)!=0 {return 5;}
            i64_hash_map.at(map^,0) match {Option.None()=>{return 15;},Option.Some(pair)=>{if pair.key!=1 || pair.value!=11{return 16;}}};
            if put(map~,10,22,20)!=0 {return 6;}
            if read(map^,1)!=11 || read(map^,10)!=22 || read(map^,19)!=30 || read(map^,-8)!=40 {return 7;}
            if erase(map~,1,11)!=0 {return 8;}
            i64_hash_map.at(map^,0) match {Option.None()=>{return 17;},Option.Some(pair)=>{if pair.key!=-8 || pair.value!=40{return 18;}}};
            if read(map^,1)!=-1 || read(map^,-8)!=40 || read(map^,10)!=22 || read(map^,19)!=30 {return 9;}
            if put(map~,28,50,-1)!=0 {return 10;}
            if i64_hash_map.len(map^)!=4 || read(map^,28)!=50 {return 11;}
            i64_hash_map.insert(map~,i64(37),i64(60)) match {
                .ok(_)=>{return 12;},
                .err(_)=>{}
            };
            if i64_hash_map.len(map^)!=4 || read(map^,37)!=-1 {return 13;}
            if erase(map~,19,30)!=0 || read(map^,10)!=22 || read(map^,28)!=50 {return 14;}
            return 0;
        }
    };
}
