extern "C" fn reg(cb:extern "C" fn(c_handle,i32)->i64,data:c_handle)->c_handle;
extern "C" fn close(token:c_handle);
struct Mark{n:i32,}
struct Event{mark:Mark,bytes:Vec<u8>,}
enum Fault{NoMemory,}
fn no_memory()->i32!Fault{return .err(Fault.NoMemory);}
fn consume(event:Event)->i32{return event.mark.n+i32(event.bytes.len());}
fn prepare()->Event!Fault{
    let mark=Mark{n:3};
    let bytes=Vec.new();
    if !bytes.reserve(1){return .err(Fault.NoMemory);}
    bytes.push(86u8);
    return Event{mark:mark,bytes:bytes};
}
fn make_body(event:Event)->#Fn^()->i32{
    return move ()->i32=>consume(event);
}
fn run()->i32!Fault{
    var f=(x:i32)->i32=>x+1;
    let event=prepare()!;
    let body=make_body(event);
    trust{let result=c_with_callback(reg,close,f~,body);if !result.0{return no_memory();};return result.1;}
}
fn main()->i32!Fault{
    var f=(x:i32)->i32=>x+1;
    let value=run()!;
    if f(4)!=5{return 99;}
    return value-4;
}
