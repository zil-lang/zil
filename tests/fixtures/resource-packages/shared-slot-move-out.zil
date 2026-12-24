struct Holder<@a>{pointer:i32^a,}
fn make<@a>(pointer:i32^a)->Holder<@a>{return Holder::<@a>{pointer:pointer};}
fn exchange<@a>(holder:Holder<@a>~,next:i32^a)->i32{
 let previous=move_out(holder.pointer);
 holder.pointer=next;
 return previous.*+holder.pointer.*;
}
fn main()->i32{
 var old=1;
 var holder=make(old^);
 let result=exchange(holder~,old^);
 if result==2{return 0;}
 return 1;
}
