import std.iter;
fn main()->i32 {
    let values=[10,20,12];
    var sum=0;
    var callback=(value:i32)=>{sum+=value;};
    iter.for_each(values[..]^,callback~);
    if sum!=42{return 1;}
    var add=(a:i32,b:i32)=>a+b;
    if iter.fold(values[..]^,0,add~)!=42{return 2;}
    var calls=0;
    var twenty=(value:i32)=>{calls+=1;return value==20;};
    if !iter.any(values[..]^,twenty~) || calls!=2{return 3;}
    calls=0;
    let found=iter.find(values[..]^,twenty~);
    found match {Option.Some(value)=>{if value!=20 || calls!=2{return 4;}},Option.None()=>{return 5;}};
    let position=iter.position(values[..]^,twenty~);
    position match {Option.Some(index)=>{if index!=1{return 6;}},Option.None()=>{return 7;}};
    var positive=(value:i32)=>value>0;
    if !iter.all(values[..]^,positive~){return 8;}
    let empty:[i32;0]=[];
    calls=0;
    if iter.any(empty[..]^,twenty~) || calls!=0{return 9;}
    if !iter.all(empty[..]^,twenty~) || calls!=0{return 10;}
    if iter.fold(empty[..]^,42,add~)!=42{return 11;}
    iter.find(empty[..]^,twenty~) match {Option.Some(_)=>{return 12;},Option.None()=>{}};
    return 0;
}
