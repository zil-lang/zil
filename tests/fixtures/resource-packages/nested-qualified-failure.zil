extern "C" fn putchar(c:i32)->i32;
struct Mark{code:i32,}
impl Drop for Mark{fn drop(self~) {unsafe{putchar(self.code);}}}
enum Fault{Stopped,}
struct Child<@a>{bytes:Vec<u8>,mark:Mark,pointer:i32~a,}
struct Outer<@a>{child:Child<@a>,}
fn make<@a>(pointer:i32~a)->Outer<@a>{
    var bytes=Vec.new();
    bytes.reserve(1);
    bytes.push(65u8);
    return Outer::<@a>{child:Child::<@a>{bytes:bytes,mark:Mark{code:70},pointer:pointer}};
}
fn stop_after_make<@a>(pointer:i32~a)->i32!Fault{
    var outer=make(pointer);
    return Fault.Stopped;
}
fn main()->i32{
    var value=1;
    stop_after_make(value~) match {
        .ok(_)=>{return 1;},
        .err(_)=>{}
    };
    if value==1{return 0;}
    return 2;
}
