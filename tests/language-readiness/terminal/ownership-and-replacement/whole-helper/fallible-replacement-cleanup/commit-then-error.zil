extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
struct P{owner:R,n:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
enum F{Bad,}
fn reset(target:P~)->i32!F{target.*=P{owner:R{code:66},n:42};return .err(F.Bad());}
fn work()->i32{var packet=P{owner:R{code:65},n:0};reset(packet~) match {.ok(_)=>{return 0;},.err(_)=>{let next=packet~;let current=next.owner;return next.n+current.code-66;}};}
fn show(n:i32){unsafe{putchar(48+n/10);putchar(48+n%10);putchar(10);}}
fn main()->i32{show(work());return 0;}
