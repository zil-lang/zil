extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
struct P{owner:R,n:i32,}
fn incoming(input:R)->R{
    var packet=P{owner:R{code:65},n:0};
    let target=packet~;
    target.*=P{owner:input,n:42};
    return packet.owner;
}
fn main()->i32{let owner=incoming(R{code:66});return owner.code-24;}
