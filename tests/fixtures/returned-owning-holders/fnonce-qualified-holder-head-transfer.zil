struct Holder<@b>{pointer:i32^b,}
fn hold<@b>(pointer:i32^b)->Holder<@b>{return Holder::<@b>{pointer:pointer};}
fn make<@a,@b>(holder:Holder<@b>~a)->#Fn()->Holder<@b>~a{
 return move()=>holder;
}
fn main()->i32{
 var value=20;
 var other=22;
 var holder=hold(value^);
 let f=make(holder~);
 let pointer=f();
 let data=pointer.pointer;
 holder.pointer=other^;
 let old=data.*;
 value=21;
 return old+holder.pointer.*+value-63;
}
