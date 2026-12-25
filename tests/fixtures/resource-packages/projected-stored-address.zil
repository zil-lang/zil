struct Child<@a>{bytes:Vec<u8>,pointer:i32~a,}
struct Outer<@a>{left:Child<@a>,right:Child<@a>,}
fn make<@a>(left:i32~a,right:i32~a)->Outer<@a>{
    var a=Vec.new();
    var b=Vec.new();
    return Outer::<@a>{left:Child::<@a>{bytes:a,pointer:left},right:Child::<@a>{bytes:b,pointer:right}};
}
fn bump<@a>(outer:Outer<@a>~){
    let pointer=outer.left.pointer;
    pointer.*=pointer.*+1;
}
fn main()->i32{
    var left=1;
    var right=5;
    if true {
        var outer=make(left~,right~);
        bump(outer~);
    }
    if left==2 {if right==5{return 0;}}
    return 1;
}
