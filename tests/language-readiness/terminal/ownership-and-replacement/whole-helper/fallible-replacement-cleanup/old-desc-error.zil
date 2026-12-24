struct R{code:i32,}
struct P{owner:R,n:i32,}
enum F{Bad,}
fn reset(target:P~)->i32!F{target.*=P{owner:R{code:66},n:42};return .err(F.Bad());}
fn main()->i32{var packet=P{owner:R{code:65},n:0};let old=packet.owner;reset(packet~) match {.ok(_)=>{return 0;},.err(_)=>{return old.code;}};}
