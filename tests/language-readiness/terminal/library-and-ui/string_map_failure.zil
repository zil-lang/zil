import std.string;
import std.string_map;
extern "C" fn probe_fail_next();

fn key(index:i32)->string.String {
    var raw=[u8(65+index)];
    string.from_utf8(raw[..]^,1) match {
        .ok(value)=>{return value;},
        .err(_)=>{return string.empty();}
    };
}
fn first_byte(value:string.String^)->u8 {let view=string.as_bytes(value);return view[0];}
fn main()->i32 {
    var map=string_map.new();
    var at:i32=0;
    while at<8 {
        string_map.insert(map~,key(at),i64(at)) match {
            .err(_)=>{return 1;},
            .ok(result)=>{if result.replaced {return 2;}}
        };
        at+=1;
    }
    if string_map.len(map^)!=8 {return 3;}
    let incoming=key(8);
    trust{probe_fail_next();}
    string_map.insert(map~,incoming,108) match {
        .ok(_)=>{return 4;},
        .err(failed)=>{
            let returned=failed.key;
            if string.byte_len(returned^)!=1 {return 5;}
            if first_byte(returned^)!=73u8 {return 6;}
            if string_map.len(map^)!=8 {return 7;}
            string_map.insert(map~,returned,108) match {
                .err(_)=>{return 8;},
                .ok(result)=>{if result.replaced {return 9;}}
            };
        }
    };
    if string_map.len(map^)!=9 {return 10;}
    return 0;
}
