struct R{code:i32,}
struct P{owner:R,n:i32,}
fn reset(target:P~)->i32{target.*=P{owner:R{code:66},n:42};return 7;}
fn fresh(input:P)->R{var packet=input;let returned=reset(packet~);return packet.owner;}
fn main()->i32{let owner=fresh(P{owner:R{code:65},n:0});return owner.code-24;}
