extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
enum E{Left(R,R,i32),Right(i32,R,R),Empty,}
enum F{Bad,}
fn fail()->i32!F{return .err(F.Bad());}
fn assemble(spare:R,n:i32)->E{return E.Right(n,R{code:68},R{code:69});}
fn reset(target:E~)->i32!F{target.*=assemble(R{code:67},fail()!);return 1;}
fn work()->i32{
    var value=E.Left(R{code:65},R{code:66},42);
    reset(value~) match {
        .ok(_)=>{return 0;},
        .err(_)=>{value match {
            E.Left(a,b,n)=>{return n+a.code+b.code-131;},
            E.Right(n,a,b)=>{return 0;},
            E.Empty()=>{return 0;}
        }}
    };
}
fn main()->i32{let n=work();unsafe{putchar(48+n/10);putchar(48+n%10);putchar(10);}return 0;}
