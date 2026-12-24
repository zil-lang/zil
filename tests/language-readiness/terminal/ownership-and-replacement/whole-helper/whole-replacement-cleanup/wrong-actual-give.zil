struct R{code:i32,}
struct P{owner:R,n:i32,}
fn reset(target:P~){target.*=P{owner:R{code:66},n:42};}
fn wrong(input:P)->R{var packet=input;var other=P{owner:R{code:67},n:0};reset(other~);return packet.owner;}
fn main()->i32{let owner=wrong(P{owner:R{code:66},n:0});return owner.code-24;}
