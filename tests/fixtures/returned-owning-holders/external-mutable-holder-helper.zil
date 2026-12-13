extern "C" fn putchar(value:i32)->i32;
resource R{code:i32}
impl Drop for R{fn drop(self:Self){unsafe{putchar(.code)}}}
package Mixed<@a>{manages owned:R;pointer:i32^a}
fn wrap<@a>(pointer:i32^a)->Mixed<@a>{return Mixed::<@a>{owned:R{code:65},pointer:pointer}}
fn rewrite<@a>(holder:Mixed<@a>~,other:i32^a){holder.pointer=other}
fn make<@a>(input:Mixed<@a>,other:i32^a)->impl FnMut()->i32{
 var holder=input
 return move()=>{let old=holder.pointer;rewrite(holder~,other);return old.*}
}
fn invoke<F:FnMut()->i32>(input:F~)->i32{return input()}
fn relay<F:FnMut()->i32>(input:F~)->i32{return invoke(input)}
fn main()->i32{
 var a=20;var b=22;var c=30;var d=32
 var f=make(wrap(a^),b^);var g=make(wrap(c^),d^)
 let first=relay(f~);a=21
 let other=relay(g~);c=31
 let answer=relay(f~)+relay(g~)
 b=23;d=33
 return first+other+answer+a+c+b+d-212
}
