struct Holder<@a>{pointer:i32~a,}
fn hold<@a>(pointer:i32~a)->Holder<@a>{return Holder::<@a>{pointer:pointer};}
fn make<@a>(holder:Holder<@a>~)->#Fn~()->i32^{
 var calls=0;
 return move()=>{calls+=1;return holder.pointer.*^;};
}
fn main()->i32{
 var value=21;
 var holder=hold(value~);
 var f=make(holder~);
 let first=f().*;
 let pointer=f();
 let second=pointer.*;
 let third=f().*;
 return first+second+third-63;
}
