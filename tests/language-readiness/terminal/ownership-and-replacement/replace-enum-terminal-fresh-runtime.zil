extern "C" fn putchar(code:i32)->i32;
extern "C" fn getchar()->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
enum E{Left(R,i32),Right(i32,R),Empty,}
fn fresh(input:E,left:bool)->R{
    var value=input;
    let target=value~;
    target.*=if left{E.Left(R{code:66},1)}else{E.Right(2,R{code:68})};
    value match {
        E.Left(r,n)=>{return r;},
        E.Right(n,r)=>{return r;},
        E.Empty()=>{return R{code:90};}
    };
}
fn main()->i32{var selector=0;unsafe{selector=getchar();}let owner=fresh(E.Left(R{code:65},1),selector==76);return owner.code*10+2;}
