extern "C" fn putchar(value:i32)->i32;
struct Ticket{code:i32,}
impl Drop for Ticket{fn drop(self~) {unsafe{putchar(self.code);}}}
fn identity<T>(value:T)->T{return value;}
fn sum<@a>(input:i32^a)->i32{
 let pair=identity::<(Ticket,i32^a)>((Ticket{code:65},input));
 let (ticket,view)=pair;
 return view.*;
}
fn main()->i32{var input:i32=42;return sum(input^)-42;}
