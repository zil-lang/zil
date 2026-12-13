extern "C" fn putchar(code:i32)->i32;
resource R{code:i32}
impl Drop for R{fn drop(self:Self){unsafe{putchar(.code)}}}
package P{manages owner:R;n:i32}
enum Fault{Bad}
fn fail()->i32!Fault{return Fault.Bad()}
fn reset(target:(P,i32)~)->i32!Fault{target.*=(P{owner:R{code:66},n:fail()!},0);return 0}
fn work()->i32{var packet=(P{owner:R{code:65},n:42},0);match reset(packet~){.ok(n)=>{return n},.err(_)=>{let(old^,_)=packet;return old.n}}}
fn main()->i32{let seen=work();unsafe{putchar(48+seen/10);putchar(48+seen%10);putchar(10)}return 0}
