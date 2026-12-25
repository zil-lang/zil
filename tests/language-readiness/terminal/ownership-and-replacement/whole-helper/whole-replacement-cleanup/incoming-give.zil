struct R{code:i32,}
struct P{owner:R,n:i32,}
fn reset(target:P~,incoming:R){target.*=P{owner:incoming,n:42};}
fn incoming(input:R)->R{var packet=P{owner:R{code:65},n:0};reset(packet~,input);return packet.owner;}
fn main()->i32{let owner=incoming(R{code:66});return owner.code-24;}
