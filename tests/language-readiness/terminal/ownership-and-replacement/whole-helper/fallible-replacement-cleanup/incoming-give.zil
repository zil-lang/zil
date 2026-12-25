struct R{code:i32,}
struct P{owner:R,n:i32,}
enum F{Bad,}
fn reset(target:P~,incoming:R)->i32!F{target.*=P{owner:incoming,n:42};return 7;}
fn incoming(input:R)->R{var packet=P{owner:R{code:65},n:0};reset(packet~,input) match {.ok(_)=>{return packet.owner;},.err(_)=>{return packet.owner;}};}
fn main()->i32{let owner=incoming(R{code:66});return owner.code-24;}
