import std.string;
import std.string_map;

fn inspect(map:string_map.StringMap^)->i32 {
    string_map.key_clone_at(map,0,2) match {
        .ok(_)=>{return 1;},
        .err(error)=>{error match {string.Error.Capacity()=>{},_=>{return 2;}}}
    };
    string_map.key_clone_at(map,0,16) match {
        .err(_)=>{return 3;},
        .ok(key)=>{if string.byte_len(key^)!=3 {return 4;}}
    };
    string_map.value_at(map,0) match {
        Option.None()=>{return 5;},
        Option.Some(value)=>{if value!=7 {return 6;}}
    };
    string_map.key_clone_at(map,1,16) match {
        .ok(_)=>{return 7;},
        .err(error)=>{error match {string.Error.Range()=>{},_=>{return 8;}}}
    };
    return 0;
}
fn main()->i32 {
    var map=string_map.new();
    string.from_utf8("猫",16) match {
        .err(_)=>{return 9;},
        .ok(key)=>{
            string_map.insert(map~,key,7) match {
                .err(_)=>{return 10;},.ok(_)=>{}
            }
        }
    };
    return inspect(map^);
}
