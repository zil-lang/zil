extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
struct P{owner:R,n:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
enum F{Bad,}
fn fail()->i32!F{return F.Bad();}
fn reset(target:P~,incoming:R,n:i32){target.*=P{owner:incoming,n:n};}
fn work()->i32!F{var packet=P{owner:R{code:65},n:0};reset(packet~,R{code:66},fail()!);return packet.n;}
fn show(n:i32){unsafe{putchar(48+n/10);putchar(48+n%10);putchar(10);}}
fn main()->i32{work() match {.ok(n)=>{show(n);return 0;},.err(_)=>{show(42);return 0;}};}
