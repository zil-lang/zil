struct R{code:i32,}
struct P{owner:R,n:i32,}
fn replace(target:P~,incoming:R){target.owner=incoming;}
fn relay(target:P~,incoming:R){replace(target,incoming);}
fn make(incoming:R)->R{
    var packet=P{owner:R{code:65},n:0};
    relay(packet~,incoming);
    return packet.owner;
}
fn result()->i32{let owner=make(R{code:66});return owner.code-24;}
