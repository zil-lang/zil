struct Holder<@a>{pointer:i32^a}
fn hold<@a>(pointer:i32^a)->Holder<@a>{return Holder::<@a>{pointer:pointer}}
fn make<@a>(holder:Holder<@a>~,other:i32^a)->impl FnMut()->i32{
 return move()=>{let old=holder.pointer;holder.pointer=other;return old.*}
}
fn step<F:FnMut()->i32>(input:F)->F{var current=input;current();return current} fn relay<F:FnMut()->i32>(input:F)->F{return step(input)}fn main()->i32{var a=20;var b=22;var holder=hold(a^);var f=relay(make(holder~,b^));a=21;let n=f();let p=holder.pointer.*;b=23;return n+p+a+b-88}
