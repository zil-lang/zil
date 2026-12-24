extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
struct P{owner:R,n:i32,}
fn fail()->i32!P{return .err(P{owner:R{code:67},n:42});}
fn reset(target:P~)->i32!P{target.*=P{owner:R{code:66},n:fail()!};return 0;}
fn work()->i32{var packet=P{owner:R{code:65},n:0};reset(packet~) match {.ok(n)=>{return n;},.err(error)=>{let old=packet.owner;return error.n+old.code-65;}};}
fn main()->i32{let seen=work();unsafe{putchar(48+seen/10);putchar(48+seen%10);putchar(10);}return 0;}
