extern "C" fn reg(cb:extern "C" fn(c_handle,i32)->i64,data:c_handle)->c_handle;
extern "C" fn close(token:c_handle);
extern "C" fn composition_drop(value:i32);
extern "C" fn composition_body(value:i32);
extern "C" fn composition_after(value:i32);
struct Mark{n:i32,}
impl Drop for Mark{fn drop(self~) {unsafe{composition_drop(self.n);}}}
struct Event{mark:Mark,bytes:Vec<u8>,}
enum Fault{NoMemory,}
fn no_memory()->i32!Fault{return .err(Fault.NoMemory);}
fn consume(event:Event)->i32{return event.mark.n+i32(event.bytes.len());}
struct Reply{mark:Mark,bytes:Vec<u8>,}
fn reply(event:Event)->Reply{return Reply{mark:event.mark,bytes:event.bytes};}
fn render(reply:Reply)->i32{
    let value=reply.mark.n+i32(reply.bytes.len());
    unsafe{composition_body(value);}
    return value;
}
fn dispatch<H:Fn(Event)->Reply>(handler:H,event:Event)->Reply{return handler(event);}
fn prepare()->Event!Fault{
    let mark=Mark{n:3};
    let bytes=Vec.new();
    if !bytes.reserve(1){return .err(Fault.NoMemory);}
    bytes.push(86u8);
    return Event{mark:mark,bytes:bytes};
}
fn make_body(event:Event)->#Fn()->i32{
    let tail=Mark{n:7};
    return move ()->i32=>{
        let handler=(event:Event)->Reply=>reply(event);
        let result=dispatch(handler,event);
        let remaining=tail.n;
        if remaining!=7{return 102;}
        return render(result);
    };
}
fn run<F:Fn~(i32)->i32>(f:F~)->i32!Fault{
    let event=prepare()!;
    let body=make_body(event);
    unsafe{let result=c_with_callback(reg,close,f,body);if !result.0{return no_memory();};return result.1;}
}
fn main()->i32!Fault{
    var f=(x:i32)->i32=>x+1;
    let outcome=run(f~);
    let after=f(4);
    if after!=5{return 99;}
    unsafe{composition_after(after);}
    let value=outcome!;
    if value!=4{return 103;}
    return value-4;
}
