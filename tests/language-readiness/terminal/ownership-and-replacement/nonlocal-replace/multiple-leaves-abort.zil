extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
struct P{first:R,second:R,n:i32,}
enum F{Bad,}
fn fail()->i32!F{return .err(F.Bad());}
fn assemble(first:R,n:i32)->P{return P{first:first,second:R{code:68},n:n};}
fn reset(target:P~)->i32!F{target.*=assemble(R{code:67},fail()!);return 0;}
fn work()->i32{
    var packet=P{first:R{code:65},second:R{code:66},n:0};
    reset(packet~) match {.ok(_)=>{},.err(_)=>{}};
    return packet.first.code-23;
}
fn main()->i32{let n=work();unsafe{putchar(48+n/10);putchar(48+n%10);putchar(10);}return 0;}
