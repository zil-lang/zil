extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
struct P{owner:R,n:i32,}
enum F{Bad,}
fn make(ok:bool)->P!F{
    if ok{return P{owner:R{code:65},n:42};}
    return F.Bad();
}
fn fail()->i32!F{return F.Bad();}
fn prepare(prepared:R,n:i32)->R{return R{code:n};}
fn work(ok:bool)->i32!F{
    var value=make(ok);
    let input=value~;
    input.* match {
        .ok(p~)=>{p.owner=prepare(R{code:66},fail()!);return p.n;},
        .err(_)=>{return 0;}
    };
}
fn result()->i32{
    work(true) match {.ok(_)=>{return 0;},.err(_)=>{return 42;}};
}
