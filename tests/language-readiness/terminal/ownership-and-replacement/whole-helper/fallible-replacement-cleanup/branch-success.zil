extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
struct P{owner:R,n:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
enum F{Bad,}
fn number(ok:bool)->i32!F{if ok{return 42;}else{return .err(F.Bad());}}
fn assemble(first:R,second:R,n:i32)->P{return P{owner:second,n:n};}
fn reset(target:P~,ok:bool)->i32!F{target.*=assemble(R{code:66},R{code:67},number(ok)!);return 7;}
fn work()->i32{var packet=P{owner:R{code:65},n:0};reset(packet~,true) match {.ok(returned)=>{let next=packet~;let current=next.owner;return next.n+current.code-67+returned-7;},.err(_)=>{let next=packet~;let current=next.owner;return next.n+current.code-23;}};}
fn show(n:i32){unsafe{putchar(48+n/10);putchar(48+n%10);putchar(10);}}
fn main()->i32{show(work());return 0;}
