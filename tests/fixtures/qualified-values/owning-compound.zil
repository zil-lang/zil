extern "C" fn putchar(value:i32)->i32;
struct Ticket{code:i32,}
impl Drop for Ticket{fn drop(self~) {unsafe{putchar(self.code);}}}
struct View<@a>{value:i32^a,}
fn identity<T>(value:T)->T{return value;}
fn sum<@a>(input:i32^a)->i32{
 let output=identity::<(Ticket,View<@a>)>((Ticket{code:65},View::<@a>{value:input}));
 let (ticket,view)=output;
 return view.value.*;
}
fn main()->i32{var input:i32=42;return sum(input^)-42;}
