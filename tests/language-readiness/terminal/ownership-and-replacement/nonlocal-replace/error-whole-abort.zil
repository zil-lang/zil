extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
struct P{owner:R,n:i32,}
enum Fault{Bad,}
fn make()->P!Fault{return P{owner:R{code:65},n:42};}
fn fail()->i32!Fault{return .err(Fault.Bad());}
fn stage(owner:R,n:i32)->P!Fault{return P{owner:owner,n:n};}
fn reset(target:(P!Fault)~)->i32!Fault{target.*=stage(R{code:66},fail()!);return 0;}
fn work()->i32{var packet=make();reset(packet~) match {.ok(n)=>{return n;},.err(_)=>{packet match {.ok(previous)=>{return previous.n;},.err(_)=>{return 0;}}}};}
fn main()->i32{let seen=work();unsafe{putchar(48+seen/10);putchar(48+seen%10);putchar(10);}return 0;}
