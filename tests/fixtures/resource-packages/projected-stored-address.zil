package Child<@a>{manages bytes:ByteBuffer;pointer:i32~a}
package Outer<@a>{left:Child<@a>;right:Child<@a>}
fn make<@a>(left:i32~a,right:i32~a)->Outer<@a>{
    var a=bytes_new()
    var b=bytes_new()
    return Outer::<@a>{left:Child::<@a>{bytes:give a,pointer:left},right:Child::<@a>{bytes:give b,pointer:right}}
}
fn bump<@a>(outer:Outer<@a>~){
    let pointer=outer.left.pointer
    pointer.*=pointer.*+1
}
fn main()->i32{
    var left=1
    var right=5
    if true {
        var outer=make(left~,right~)
        bump(outer~)
    }
    if left==2 {if right==5{return 0}}
    return 1
}
