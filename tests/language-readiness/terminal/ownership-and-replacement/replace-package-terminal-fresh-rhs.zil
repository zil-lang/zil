extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
struct P{owner:R,n:i32,}
fn fresh(input:P)->R{
    var packet=input;
    let target=packet~;
    target.*=P{owner:R{code:66},n:42};
    return packet.owner;
}
fn main()->i32{let owner=fresh(P{owner:R{code:65},n:0});return owner.code-24;}
