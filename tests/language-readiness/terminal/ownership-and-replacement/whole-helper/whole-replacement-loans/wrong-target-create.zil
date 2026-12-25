struct R{code:i32,}
struct P{owner:R,n:i32,}
fn reset(target:P~){target.*=P{owner:R{code:66},n:42};}
fn fresh(input:P)->R{var packet=input;var other=P{owner:R{code:65},n:0};reset(other~);return packet.owner;}
fn main()->i32{let next=fresh(P{owner:R{code:65},n:0});return next.code;}
