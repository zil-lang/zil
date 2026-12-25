extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
struct P{owner:R,n:i32,}
fn populated(code:i32)->Vec<P>{let cells:Vec<P>=Vec.new();cells.reserve(1);cells.push(P{owner:R{code:code},n:42});return cells;}
enum Fault{Bad,}
fn fail()->i32!Fault{return .err(Fault.Bad());}
fn stage(prepared:Vec<P>,n:i32)->Vec<P>{return prepared;}
fn attempt()->i32!Fault{var cells=populated(65);cells=stage(populated(66),fail()!);let current=cells.at(0);return current.n;}
fn work()->i32{attempt() match {.ok(n)=>{return n;},.err(_)=>{return 42;}};}
fn main()->i32{let seen=work();unsafe{putchar(48+seen/10);putchar(48+seen%10);putchar(10);}return 0;}
