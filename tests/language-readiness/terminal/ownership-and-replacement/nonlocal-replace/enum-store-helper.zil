extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
struct P{owner:R,n:i32,}
fn populated(code:i32)->Vec<P>{let cells:Vec<P>=Vec.new();cells.reserve(1);cells.push(P{owner:R{code:code},n:42});return cells;}
enum E{Left(Vec<P>),Right(Vec<P>),}
fn reset(target:E~){target.*=E.Right(populated(66));}
fn work()->i32{var value=E.Left(populated(65));reset(value~);value match {E.Left(cells)=>{let current=cells.at(0);return current.n;},E.Right(cells)=>{let current=cells.at(0);return current.n;}};}
fn main()->i32{let seen=work();unsafe{putchar(48+seen/10);putchar(48+seen%10);putchar(10);}return 0;}
