struct Child<@a>{bytes:Vec<u8>,pointer:i32~a,}
struct Outer<@a>{child:Child<@a>,}
fn make<@a>(pointer:i32~a)->Outer<@a>{
    var bytes=Vec.new();
    bytes.reserve(1);
    bytes.push(65u8);
    return Outer::<@a>{child:Child::<@a>{bytes:bytes,pointer:pointer}};
}
fn choose<@a,@b>(flag:bool,left:Outer<@a>~b,right:Outer<@a>~b)->Outer<@a>~b{
    if flag{return left;}
    return right;
}
fn exercise<@a>(flag:bool,p1:i32~a,p2:i32~a){
    var b1=Vec.new();
    var b2=Vec.new();
    var x=Outer::<@a>{child:Child::<@a>{bytes:b1,pointer:p1}};
    var y=Outer::<@a>{child:Child::<@a>{bytes:b2,pointer:p2}};
    let selected=choose(flag,x~,y~);
    let pointer=selected.child.pointer;
    pointer.*=pointer.*+1;
}
fn main()->i32{
    var left=9;
    var right=16;
    exercise(true,left~,right~);
    exercise(false,left~,right~);
    if left==10 {if right==17{return 0;}}
    return 2;
}
