extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
enum E{Left(R,i32),Right(i32,R),Empty,}
fn work(left:bool)->i32{
    var value=E.Left(R{code:65},1);
    let neighbor=R{code:67};
    let target=value~;
    target.*=if left{E.Right(2,R{code:66})}else{E.Left(R{code:66},1)};
    value match {
        E.Left(r^,n)=>{return n*100+r.code;},
        E.Right(n,r^)=>{return n*100+r.code;},
        E.Empty()=>{return 99;}
    };
}
fn main()->i32{return work(true);}
