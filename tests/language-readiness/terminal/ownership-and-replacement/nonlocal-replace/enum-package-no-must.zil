extern "C" fn putchar(code:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
struct P{first:R,second:R,n:i32,}
enum E{Left(P),Right(P),}
fn reset(target:E~,left:bool){target.*=if left{E.Left(P{first:R{code:67},second:R{code:68},n:42})}else{E.Right(P{first:R{code:69},second:R{code:70},n:43})};}
fn bad(input:E)->R{var value=input;reset(value~,true);value match {E.Left(packet)=>{return packet.first;},E.Right(packet)=>{return packet.first;}};}
fn main()->i32{let result=bad(E.Left(P{first:R{code:65},second:R{code:66},n:0}));return result.code;}
