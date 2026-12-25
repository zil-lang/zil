extern "C" fn putchar(value:i32)->i32;
struct Ticket{code:i32,}
impl Drop for Ticket{fn drop(self~) {unsafe{putchar(self.code);}}}
fn identity<T>(value:T)->T{return value;}
fn observe<T:Copy>(value:Ticket,count:T)->T{return count;}
fn main()->i32{
 let owner=Ticket{code:65};
 let moved=identity::<Ticket>(owner);
 let forwarded=identity(moved);
 let fresh=identity(Ticket{code:66});
 return observe(Ticket{code:67},42)-42;
}
