extern "C" fn putchar(c:i32)->i32;
resource Mark{code:i32}
impl Drop for Mark{fn drop(self:Self){unsafe{putchar(.code)}}}
package Child<@a>{manages bytes:ByteBuffer;manages mark:Mark;pointer:i32~a}
package Outer<@a>{child:Child<@a>}
fn make<@a>(pointer:i32~a)->Outer<@a>{
    var bytes=bytes_new()
    bytes_reserve(bytes,1)
    bytes_push(bytes,65u8)
    return Outer::<@a>{child:Child::<@a>{bytes:give bytes,mark:Mark{code:77},pointer:pointer}}
}
fn swap<@a>(child:Child<@a>~,next:i32~a)->i32~a{
 let previous=move_out(child.pointer)
 child.pointer=next
 return previous
}
fn main()->i32{
    var value=1
    var next=41
    if true{
        var outer=make(value~)
        let previous=swap(outer.child~,next~)
        previous.*=previous.*+1
        let current=outer.child.pointer
        current.*=current.*+1
    }
    if value==2 && next==42{return 0}
    return 1
}
