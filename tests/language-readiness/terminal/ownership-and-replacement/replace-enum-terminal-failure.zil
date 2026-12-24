extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
enum E{Left(R,i32),Right(i32,R),Empty,}
enum F{Bad,}
fn fail()->i32!F{return F.Bad();}
fn assemble(packet:E,n:i32)->E{return packet;}
fn work()->i32!F{
    var value=E.Left(R{code:65},1);
    let target=value~;
    target.*=assemble(E.Right(42,R{code:66}),fail()!);
    value match {
        E.Left(r,n)=>{return n+r.code;},
        E.Right(n,r)=>{return n+r.code;},
        E.Empty()=>{return 99;}
    };
}
fn main()->i32{work() match {.ok(_)=>{return 0;},.err(_)=>{return 42;}};}
