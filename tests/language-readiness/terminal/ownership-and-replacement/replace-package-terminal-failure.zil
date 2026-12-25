extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
struct P{owner:R,n:i32,}
enum F{Bad,}
fn fail()->i32!F{return F.Bad();}
fn assemble(spare:R,n:i32)->P{return P{owner:R{code:n},n:42};}
fn work()->i32!F{
    var packet=P{owner:R{code:65},n:0};
    let target=packet~;
    target.*=assemble(R{code:66},fail()!);
    return packet.n;
}
fn main()->i32{work() match {.ok(_)=>{return 0;},.err(_)=>{return 42;}};}
