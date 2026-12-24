extern "C" fn putchar(code:i32)->i32;
struct Token { code:i32, }
impl Drop for Token { fn drop(self~) { unsafe { putchar(self.code); } } }
struct Good { token:Token, n:i32, }
struct Failure { token:Token, n:i32, }
fn make(ok:bool)->Good!Failure {
    if ok { return Good { token:Token { code:65 }, n:20 }; }
    return .err(Failure { token:Token { code:66 }, n:22 });
}
fn work(ok:bool)->i32 {
    var n=0;
    make(ok) match {
        .ok(p)=>{ let inside=p.n; n=inside; },
        .err(p)=>{ let inside=p.n; n=inside; }
    };
    unsafe { putchar(88); }
    return n;
}
fn result()->i32 { return work(true)+work(false); }
