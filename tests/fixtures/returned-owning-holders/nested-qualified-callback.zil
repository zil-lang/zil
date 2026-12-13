extern "C" fn putchar(value:i32)->i32;
resource R{code:i32}
impl Drop for R{fn drop(self:Self){unsafe{putchar(.code)}}}
package Mixed<@a>{manages owned:R;pointer:i32^a}
fn wrap<@a>(pointer:i32^a)->Mixed<@a>{return Mixed::<@a>{owned:R{code:65},pointer:pointer}}
fn make<@a>(input:Mixed<@a>,other:i32^a)->impl FnMut()->i32{
 var holder=input
 return move()=>{let old=holder.pointer;holder.pointer=other;return old.*}
}
fn nested<F:FnMut()->i32>(input:F)->impl FnMut()->i32{var current=input;return move()=>current()}
fn main()->i32{
 var a=20;var b=22;var f=nested(make(wrap(a^),b^))
 let first=f();a=21;let second=f();b=23
 return first+second+a+b-86
}
