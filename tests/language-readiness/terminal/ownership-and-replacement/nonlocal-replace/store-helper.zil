extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
struct P{owner:R,n:i32,}
fn reset(target:P~){target.*=P{owner:R{code:66},n:42};}
fn reset_store(cells:Vec<P>){let target=cells.at_mut(0);target.*=P{owner:R{code:66},n:42};}
fn empty()->Vec<P>{return Vec.new();}
fn work()->i32{let cells=empty();cells.reserve(2);cells.push(P{owner:R{code:65},n:0});reset_store(cells);let next=cells.at_mut(0);let current=next.owner;return next.n+current.code-66;}
fn main()->i32{let seen=work();unsafe{putchar(48+seen/10);putchar(48+seen%10);putchar(10);}return 0;}
