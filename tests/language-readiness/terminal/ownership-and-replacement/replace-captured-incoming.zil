struct R{code:i32,}
struct P{owner:R,n:i32,}
fn make(incoming:R)->R{
    var pair=(P{owner:R{code:65},n:0},0);
    let target=pair~;
    let replace=move()->()=>{let(packet~,_)=target.*;packet.owner=incoming;};
    replace();
    let(packet,_)=pair;
    return packet.owner;
}
fn result()->i32{let owner=make(R{code:66});return owner.code-24;}
