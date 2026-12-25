extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
struct P{owner:R,n:i32,}
enum Fault{Bad,}
fn fail()->i32!Fault{return .err(Fault.Bad());}
fn reset(target:P~)->R!Fault{target.*=P{owner:R{code:66},n:fail()!};return R{code:67};}
fn work()->i32{var packet=P{owner:R{code:65},n:0};reset(packet~) match {.ok(extra)=>{return extra.code;},.err(_)=>{let old=packet.owner;return old.code-23;}};}
fn main()->i32{let seen=work();unsafe{putchar(48+seen/10);putchar(48+seen%10);putchar(10);}return 0;}
