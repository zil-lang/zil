extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
enum E{Left(R,i32),Right(i32,R),Empty,}
fn incoming(input:R)->R{
    var value=E.Left(R{code:65},1);
    let target=value~;
    target.*=E.Right(42,input);
    value match {
        E.Left(r,n)=>{return r;},
        E.Right(n,r)=>{return r;},
        E.Empty()=>{return R{code:90};}
    };
}
fn main()->i32{let owner=incoming(R{code:66});return owner.code-24;}
