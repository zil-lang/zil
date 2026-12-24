extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
struct P{owner:R,n:i32,}
fn replace(target:P~){target.owner=R{code:66};}
fn relay(target:P~){replace(target);}
fn make()->R{
    var packet=P{owner:R{code:65},n:0};
    relay(packet~);
    return packet.owner;
}
fn result()->i32{let owner=make();return owner.code-24;}
