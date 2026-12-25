struct Holder<@a>{pointer:i32^a,}
fn hold<@a>(pointer:i32^a)->Holder<@a>{return Holder::<@a>{pointer:pointer};}
fn make<@a>(holder:Holder<@a>~,other:i32^a)->#Fn~()->i32{
 return move()=>{let old=holder.pointer;holder.pointer=other;return old.*;};
}
fn invoke<F:Fn~()->i32>(f:F~)->i32{return f();} fn relay<F:Fn~()->i32>(f:F~)->i32{return invoke(f);} fn main()->i32{
 var a=20;var b=22;var holder=hold(a^);
 var f=make(holder~,b^);
 let first=relay(f~);a=21;let second=relay(f~);
 let current=holder.pointer.*;b=23;
 return first+second+current+a+b-108;
}
