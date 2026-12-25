extern "C" fn reg(cb:extern "C" fn(c_handle,i32)->i64,data:c_handle)->c_handle;
extern "C" fn close(token:c_handle);
struct Mark{n:i32,}
struct Event{mark:Mark,bytes:Vec<u8>,}
enum Fault{NoMemory,}
fn no_memory()->i32!Fault{return .err(Fault.NoMemory);}
fn consume(event:Event)->i32{return event.mark.n+i32(event.bytes.len());}
fn run<F:Fn~(i32)->i32>(f:F~,event:Event)->i32{
    let body=move ()->i32=>consume(event);
    unsafe{let result=c_with_callback(reg,close,f,body);return result.1;}
}
fn prepare_and_run()->i32!Fault{
    let mark=Mark{n:3};
    let bytes=Vec.new();
    if !bytes.reserve(1){return no_memory();}
    bytes.push(86u8);
    let event=Event{mark:mark,bytes:bytes};
    var f=(x:i32)->i32=>x+1;
    return run(f~,event);
}
fn main()->i32{_ = prepare_and_run();return 0;}
