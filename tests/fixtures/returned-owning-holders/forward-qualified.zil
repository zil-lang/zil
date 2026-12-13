extern "C" fn putchar(value:i32)->i32;
resource R{code:i32}
impl Drop for R{fn drop(self:Self){unsafe{putchar(.code)}}}
package Mixed<@a>{manages owned:R;pointer:i32^a}
fn wrap<@a>(pointer:i32^a)->Mixed<@a>{return Mixed::<@a>{owned:R{code:65},pointer:pointer}}
fn make<@a>(input:Mixed<@a>,other:i32^a)->impl FnMut()->i32{
 var holder=input
 return move()=>{let old=holder.pointer;holder.pointer=other;return old.*}
}
fn keep<F:FnMut()->i32>(input:F)->F{return input}
fn relay<F:FnMut()->i32>(input:F)->F{return keep(input)}
fn main()->i32{let a=20;let b=22;var f=relay(make(wrap(a^),b^));let first=f();let second=f();return first+second-42}
