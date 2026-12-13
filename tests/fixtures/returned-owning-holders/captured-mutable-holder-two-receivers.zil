struct Holder<@a>{pointer:i32^a}
fn hold<@a>(pointer:i32^a)->Holder<@a>{return Holder::<@a>{pointer:pointer}}
fn make<@a>(holder:Holder<@a>~,other:i32^a)->impl FnMut()->i32{
 return move()=>{let old=holder.pointer;holder.pointer=other;return old.*}
}
fn invoke<F:FnMut()->i32>(f:F~)->i32{return f()} fn relay<F:FnMut()->i32>(f:F~)->i32{return invoke(f)}fn main()->i32{var a=20;var b=22;var c=30;var d=32;var holder=hold(a^);var another=hold(c^);var f=make(holder~,b^);var g=make(another~,d^);let first=relay(f~);a=21;let third=relay(g~);c=31;let second=relay(f~);let fourth=relay(g~);let x=holder.pointer.*;let y=another.pointer.*;b=23;d=33;return first+second+third+fourth+x+y+a+b+c+d-266}
