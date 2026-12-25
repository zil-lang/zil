extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
struct P{owner:R,n:i32,}
fn populated(code:i32)->Vec<P>{let cells:Vec<P>=Vec.new();cells.reserve(1);cells.push(P{owner:R{code:code},n:42});return cells;}
fn work()->i32{var value=(populated(65),0);let target=value~;target.*=(populated(66),0);let (cells,n)=value;let current=cells.at(0);return current.n+n;}
fn main()->i32{let seen=work();unsafe{putchar(48+seen/10);putchar(48+seen%10);putchar(10);}return 0;}
