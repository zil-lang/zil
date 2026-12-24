extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
struct P{owner:R,n:i32,}
enum F{Bad,}
fn fail()->i32!F{return F.Bad();}
fn make(spare:R,n:i32)->R{return R{code:n};}
fn replace(target:P~)->i32!F{
    target.owner=make(R{code:66},fail()!);
    return 0;
}
fn result()->i32{
    var packet=P{owner:R{code:65},n:0};
    replace(packet~) match {
        .ok(_)=>{return 0;},
        .err(_)=>{return packet.owner.code-23;}
    };
}
