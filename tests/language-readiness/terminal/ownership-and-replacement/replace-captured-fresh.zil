extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
struct P{owner:R,n:i32,}
fn make()->R{
    var pair=(P{owner:R{code:65},n:0},0);
    let target=pair~;
    var replace=()->()=>{let(packet~,_)=target.*;packet.owner=R{code:66};};
    replace();
    let(packet,_)=pair;
    return packet.owner;
}
fn result()->i32{let owner=make();return owner.code-24;}
