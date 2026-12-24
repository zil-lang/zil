extern "C" fn putchar(value:i32)->i32;
trait Read {fn read(self:Self^)->i32;}
struct Ticket {code:i32,}
impl Drop for Ticket {fn drop(self~) {unsafe{putchar(self.code);}}}
struct Object {ticket:Ticket, value:i32,}
impl Read for Object {fn read(self:Self^)->i32{return self.value;}}
fn make(owner:Box<dyn Read>,pointer:i32^)->#Fn^()->i32{return move()=>owner.read()+pointer.*;}
fn keep<F:Fn^()->i32>(input:F)->F{return input;}
fn main()->i32 {
    let number=22;
    box_new::<dyn Read>(Object{ticket:Ticket{code:65},value:20}) match {
        .err(_)=>{return 1;},
        .ok(owner)=>{let callback=keep(make(owner,number^));return callback()-42;}
    };
}
