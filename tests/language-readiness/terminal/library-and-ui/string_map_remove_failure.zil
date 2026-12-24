import std.string;
import std.string_map;
extern "C" fn probe_fail_next();

fn main()->i32 {
    var map=string_map.new();
    string_map.insert(map~,string.empty(),1) match {
        .err(_)=>{return 1;},.ok(_)=>{}
    };
    string.from_utf8("x",4) match {
        .err(_)=>{return 2;},
        .ok(key)=>{
            string_map.insert(map~,key,2) match {
                .err(_)=>{return 3;},.ok(_)=>{}
            };
        }
    };
    let query=string.empty();
    trust{probe_fail_next();}
    string_map.remove(map~,query^) match {
        .ok(_)=>{return 4;},.err(_)=>{}
    };
    if string_map.len(map^)!=2 {return 5;}
    string_map.get(map^,query^) match {
        Option.None()=>{return 6;},
        Option.Some(value)=>{if value!=1 {return 7;}}
    };
    string_map.remove(map~,query^) match {
        .err(_)=>{return 8;},
        .ok(found)=>{
            let old:Option<i64>=found;
            old match {
                Option.None()=>{return 9;},
                Option.Some(value)=>{if value!=1 {return 10;}}
            };
        }
    };
    if string_map.len(map^)!=1 {return 11;}
    return 0;
}
