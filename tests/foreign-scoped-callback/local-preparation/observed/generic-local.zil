extern "C" fn reg(cb:extern "C" fn(c_handle,i32)->i64,data:c_handle)->c_handle;
extern "C" fn close(token:c_handle);
extern "C" fn preparation_drop(value:i32);
extern "C" fn preparation_body(value:i32);
extern "C" fn preparation_after(value:i32);
struct Mark{n:i32,}
impl Drop for Mark{fn drop(self~) {unsafe{preparation_drop(self.n);}}}
struct Event{mark:Mark,bytes:Vec<u8>,}
enum Fault{NoMemory,}
fn no_memory()->i32!Fault{return .err(Fault.NoMemory);}
fn consume(event:Event)->i32{
    let value=event.mark.n+i32(event.bytes.len());
    unsafe{preparation_body(value);}
    return value;
}
fn run<F:Fn~(i32)->i32>(f:F~)->i32!Fault{
    let mark=Mark{n:3};
    let bytes=Vec.new();
    if !bytes.reserve(1){return no_memory();}
    bytes.push(86u8);
    let event=Event{mark:mark,bytes:bytes};
    let body=move ()->i32=>consume(event);
    unsafe{let result=c_with_callback(reg,close,f,body);return result.1;}
}
fn main()->i32{
    var f=(x:i32)->i32=>x+1;
    _ = run(f~);
    let after=f(4);
    if after!=5{return 101;}
    unsafe{preparation_after(after);}
    return 0;
}
