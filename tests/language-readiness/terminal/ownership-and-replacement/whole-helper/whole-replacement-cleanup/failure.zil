extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
struct P{owner:R,n:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
enum F{Bad,}
fn fail()->i32!F{return F.Bad();}
fn assemble(spare:R,n:i32)->P{return P{owner:R{code:n},n:42};}
fn reset(target:P~)->i32!F{target.*=assemble(R{code:66},fail()!);return 0;}
fn work()->i32{var packet=P{owner:R{code:65},n:0};reset(packet~) match {.ok(_)=>{return 0;},.err(_)=>{let next=packet~;let current=next.owner;return next.n+current.code-23;}};}
fn main()->i32{let seen=work();unsafe{putchar(48+seen/10);putchar(48+seen%10);putchar(10);}return 0;}
