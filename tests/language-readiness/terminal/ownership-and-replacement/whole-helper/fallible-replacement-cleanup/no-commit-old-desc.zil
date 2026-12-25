struct R{code:i32,}
struct P{owner:R,n:i32,}
enum F{Bad,}
fn reset(target:P~)->i32!F{return .err(F.Bad());}
fn main()->i32{var packet=P{owner:R{code:42},n:0};let old=packet.owner;reset(packet~) match {.ok(_)=>{return 0;},.err(_)=>{return old.code;}};}
