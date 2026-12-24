struct R{code:i32,}
struct P{owner:R,n:i32,}
fn reset(target:P~)->i32{target.*=P{owner:R{code:66},n:42};return 0;}
fn relay(input:P)->R{var packet=input;reset(packet~);return packet.owner;}
fn main()->i32{let current=relay(P{owner:R{code:65},n:0});return current.code-24;}
