extern "C" fn putchar(value:i32)->i32;
resource R{code:i32}
impl Drop for R{fn drop(self:Self){unsafe{putchar(.code)}}}
package Mixed<@a>{manages owned:R;pointer:i32^a}
fn wrap<@a>(pointer:i32^a)->Mixed<@a>{return Mixed::<@a>{owned:R{code:65},pointer:pointer}}
fn make<@a>(input:Mixed<@a>,other:i32^a)->impl FnMut()->i32{
 var holder=input
 return move()=>{let old=holder.pointer;holder.pointer=other;return old.*}
}
fn step<F:FnMut()->i32>(input:F)->F{var current=input;current();return current}
fn through<F:FnMut()->i32>(input:F)->F{return step(input)}
fn main()->i32{var a=20;var b=22;var f=through(make(wrap(a^),b^));a=21;let answer=f();b=23;return answer+a+b-66}
