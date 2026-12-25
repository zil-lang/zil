struct Holder<@a>{pointer:i32^a,}
fn hold<@a>(pointer:i32^a)->Holder<@a>{return Holder::<@a>{pointer:pointer};}
fn make<@a>(holder:Holder<@a>~)->#Fn^()->i32^{return move()=>holder.pointer;}
fn main()->i32{
 var a=20;
 var b=22;
 var holder=hold(a^);
 var pointer=holder.pointer;
 if true {let f=make(holder~);pointer=f();}
 holder.pointer=b^;
 let old=pointer.*;
 a=21;
 return old+holder.pointer.*+a-63;
}
