extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
struct P{owner:R,n:i32,}
fn reset(target:P~)->R{target.*=P{owner:R{code:66},n:42};return R{code:67};}
fn wrap(input:P)->R{var packet=input;let extra=reset(packet~);return packet.owner;}
fn main()->i32{let owner=wrap(P{owner:R{code:65},n:0});return owner.code;}
