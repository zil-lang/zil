struct Holder<@a>{pointer:i32~a}
fn hold<@a>(pointer:i32~a)->Holder<@a>{return Holder::<@a>{pointer:pointer}}
fn make<@a>(holder:Holder<@a>~,other:i32~a)->impl FnOnce()->i32{
 return move()=>{holder.pointer=give other;return 0}
}
fn main()->i32{
 var a=20
 var b=22
 var holder=hold(a~)
 let f=make(holder~,b~)
 f()
 a=21
 let result=holder.pointer.*
 return result+a-43
}
