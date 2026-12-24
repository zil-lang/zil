extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
struct P{owner:R,n:i32,}
struct Failure{owner:R,n:i32,}
fn make_ok()->P!Failure{return P{owner:R{code:65},n:21};}
fn make_err()->P!Failure{return .err(Failure{owner:R{code:67},n:21});}
fn work_ok()->i32{
    var value=make_ok();
    value match {
        .ok(p~)=>{p.owner=R{code:66};return p.n;},
        .err(_)=>{return 0;}
    };
}
fn work_err()->i32{
    var value=make_err();
    value match {
        .ok(_)=>{return 0;},
        .err(p~)=>{p.owner=R{code:68};return p.n;}
    };
}
fn result()->i32{return work_ok()+work_err();}
