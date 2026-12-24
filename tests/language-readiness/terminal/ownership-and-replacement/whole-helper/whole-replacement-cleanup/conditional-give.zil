struct R{code:i32,}
struct P{owner:R,n:i32,}
fn reset(target:P~,change:bool){if change{target.*=P{owner:R{code:66},n:42};}}
fn conditional(input:P,change:bool)->R{var packet=input;reset(packet~,change);return packet.owner;}
fn main()->i32{let owner=conditional(P{owner:R{code:66},n:0},false);return owner.code-24;}
