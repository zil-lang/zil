import std.collections;

fn map_checks()->i32!collections.Error {
    var map=collections.map_new();
    var key:i64=-9;
    while key<10 {
        let result=collections.map_insert(map~,key,key*3)!;
        if result.replaced {return 1;}
        key+=1;
    }
    if collections.map_len(map^)!=19 {return 2;}
    let replaced=collections.map_insert(map~,0,42)!;
    if !replaced.replaced || replaced.previous!=0 || collections.map_len(map^)!=19 {return 3;}
    collections.map_get(map^,0) match {
        Option.None()=>{return 4;},
        Option.Some(value)=>{if value!=42 {return 5;}}
    };
    collections.map_get(map^,99) match {
        Option.None()=>{},
        Option.Some(_)=>{return 6;}
    };
    let removed=collections.map_remove(map~,-9)!;
    if !removed.found || removed.value!=-27 || collections.map_len(map^)!=18 {return 7;}
    let missing=collections.map_remove(map~,-9)!;
    if missing.found || collections.map_len(map^)!=18 {return 8;}
    collections.map_get(map^,9) match {
        Option.None()=>{return 9;},
        Option.Some(value)=>{if value!=27 {return 10;}}
    };
    return 0;
}

fn set_checks()->i32!collections.Error {
    var set=collections.set_new();
    var key:i64=-9;
    while key<10 {
        if !collections.set_insert(set~,key)! {return 11;}
        key+=1;
    }
    if collections.set_len(set^)!=19 || !collections.set_contains(set^,-9) {return 12;}
    if collections.set_insert(set~,0)! || collections.set_len(set^)!=19 {return 13;}
    if !collections.set_remove(set~,-9)! || collections.set_contains(set^,-9) {return 14;}
    if collections.set_remove(set~,-9)! || !collections.set_contains(set^,9) {return 15;}
    return 0;
}

fn main()->i32!collections.Error {
    let map=map_checks()!;
    if map!=0 {return map;}
    return set_checks();
}
