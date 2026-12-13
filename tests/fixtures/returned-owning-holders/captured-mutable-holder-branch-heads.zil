struct Holder<@a>{pointer:i32^a}
fn hold<@a>(pointer:i32^a)->Holder<@a>{return Holder::<@a>{pointer:pointer}}
fn make<@a>(holder:Holder<@a>~,other:i32^a)->impl FnMut()->i32{
 return move()=>{let old=holder.pointer;holder.pointer=other;return old.*}
}
fn main()->i32{let choose=true;var a=20;var b=22;var left=hold(a^);var right=hold(a^);var f=make(if choose {left~}else{right~},b^);f();let x=left.pointer.*;let y=right.pointer.*;return x+y-42}
