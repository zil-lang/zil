struct Holder<@a>{pointer:i32^a,}
fn hold<@a>(pointer:i32^a)->Holder<@a>{return Holder::<@a>{pointer:pointer};}
fn make<@a,@b>(holder:Holder<@a>~,other:i32^b)->#Fn~()->i32{
 return move()=>{let old=holder.pointer;holder.pointer=other;return old.*;};
}
fn main()->i32{
 var a=20;var b=22;var holder=hold(a^);
 var f=make(holder~,b^);
 let first=f();a=21;let second=f();
 let current=holder.pointer.*;b=23;
 return first+second+current+a+b-108;
}
