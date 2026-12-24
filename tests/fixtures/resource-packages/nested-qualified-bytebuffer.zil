struct Child<@a>{bytes:Vec<u8>,pointer:i32~a,}
struct Outer<@a>{child:Child<@a>,}
fn make<@a>(pointer:i32~a)->Outer<@a>{
    var bytes=Vec.new();
    bytes.reserve(1);
    bytes.push(65u8);
    return Outer::<@a>{child:Child::<@a>{bytes:bytes,pointer:pointer}};
}
fn bump<@a>(outer:Outer<@a>~){
    let pointer=outer.child.pointer;
    pointer.*=pointer.*+1;
}
fn main()->i32{
    var value=1;
    if true{
        var outer=make(value~);
        bump(outer~);
    }
    if value==2{return 0;}
    return 1;
}
