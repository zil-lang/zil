import std.collections;
extern "C" fn probe_fail_next();

fn main()->i32 {
    var map=collections.map_new();
    var key:i64=0;
    while key<8 {
        collections.map_insert(map~,key,key+100) match {
            .ok(_)=>{},
            .err(_)=>{return 1;}
        };
        key+=1;
    }
    let capacity=collections.map_capacity(map^);
    unsafe{probe_fail_next();}
    collections.map_insert(map~,8,108) match {
        .ok(_)=>{return 2;},
        .err(_)=>{}
    };
    if collections.map_len(map^)!=8 || collections.map_capacity(map^)!=capacity {return 3;}
    key=0;
    while key<8 {
        collections.map_get(map^,key) match {
            Option.None()=>{return 4;},
            Option.Some(value)=>{if value!=key+100 {return 5;}}
        };
        key+=1;
    }
    collections.map_get(map^,8) match {
        Option.None()=>{},
        Option.Some(_)=>{return 6;}
    };
    collections.map_insert(map~,8,108) match {
        .ok(result)=>{if result.replaced {return 7;}},
        .err(_)=>{return 8;}
    };
    if collections.map_len(map^)!=9 {return 9;}
    return 0;
}
