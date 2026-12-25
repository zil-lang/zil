extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
struct P{owner:R,n:i32,}
enum F{Bad,}
fn make(ok:bool)->P!F{
    if ok{return P{owner:R{code:65},n:42};}
    return .err(F.Bad());
}
fn work(ok:bool)->i32{
    var value=make(ok);
    let input=value~;
    input.* match {
        .ok(p~)=>{p.owner=R{code:66};return p.n+p.owner.code-66;},
        .err(_)=>{return 0;}
    };
}
fn result()->i32{return work(true)+work(false);}
