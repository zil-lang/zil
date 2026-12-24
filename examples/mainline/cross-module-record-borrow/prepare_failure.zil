
extern "C" fn putchar(x:i32)->i32;
struct R{code:i32,n:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
impl R{fn peek(self:Self^)->i32=>.n;fn consume(self:Self)->i32=>.n;}
fn read(r:R^)->i32=>r.n;
fn write(r:R,n:i32){r.n=n;}
enum E{Fail,} impl R{fn combine(self:Self^,value:i32)->i32=>.n+value;} fn fail()->i32!E=>E.Fail;fn main()->i32!E{let r=R{code:65,n:42};return r.combine(fail()!);}