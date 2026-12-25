extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
struct P{owner:R,n:i32,}
fn work()->i32{
    let items:Vec<P>=Vec.new();
    if !items.reserve(1){return 1;}
    items.push(P{owner:R{code:65},n:0}) match {
        .ok(_)=>{},.err(_)=>{return 2;}
    };
    let target=items.at_mut(0);
    target.*=P{owner:R{code:66},n:42};
    return target.n;
}
fn main()->i32{let n=work();unsafe{putchar(48+n/10);putchar(48+n%10);putchar(10);}return 0;}
