extern "C" fn reg(cb:extern "C" fn(c_handle,i32)->i64,data:c_handle)->c_handle contract{provides(static_callbacks(),scoped_callback_register());effects(ffi);};
extern "C" fn close(token:c_handle) contract{provides(static_callbacks(),scoped_callback_close());effects(ffi);};
resource Mark{n:i32}
package Event{manages mark:Mark;manages bytes:ByteBuffer}
enum Fault{NoMemory}
fn no_memory()->i32!Fault{return Fault.NoMemory}
fn consume(event:Event)->i32{return event.mark.n+i32(bytes_len(event.bytes))}
fn prepare()->Event!Fault{
    let mark=Mark{n:3}
    let bytes=bytes_new()
    if !bytes_reserve(bytes,1){return Fault.NoMemory}
    bytes_push(bytes,86u8)
    return Event{mark:give mark,bytes:give bytes}
}
fn run<F:FnMut(i32)->i32>(f:F~)->i32!Fault{
    let event=prepare()!
    let body=move ()->i32=>consume(event)
    unsafe{let result=c_with_callback(reg,close,f,body);if !result.0{return no_memory()};return result.1}
}
fn outer<F:FnMut(i32)->i32>(f:F~)->i32!Fault{
    let value=run(f)!
    return value
}
fn main()->i32!Fault{
    var f=(x:i32)->i32=>x+1
    let value=outer(f~)!
    if f(4)!=5{return 99}
    return value-4
}
