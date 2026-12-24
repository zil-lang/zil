extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
enum E{Left(R,i32),Right(i32,R),Empty,}
fn fresh(input:E)->R{
    var value=input;
    let target=value~;
    target.*=E.Right(42,R{code:66});
    value match {
        E.Left(r,n)=>{return r;},
        E.Right(n,r)=>{return r;},
        E.Empty()=>{return R{code:90};}
    };
}
fn main()->i32{let owner=fresh(E.Left(R{code:65},1));return owner.code-24;}
