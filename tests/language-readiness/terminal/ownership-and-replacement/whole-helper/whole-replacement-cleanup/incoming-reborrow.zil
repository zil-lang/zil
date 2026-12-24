struct R{code:i32,}
struct P{owner:R,n:i32,}
fn reset(target:P~,incoming:R){target.*=P{owner:incoming,n:42};}
fn main()->i32{var packet=P{owner:R{code:65},n:0};reset(packet~,R{code:66});let next=packet~;let current=next.owner;return next.n+current.code-66;}
