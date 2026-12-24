extern "C" fn getchar()->i32;
extern "C" fn putchar(code:i32)->i32;
pub fn read()->i32{unsafe{return getchar();}}
pub fn emit(code:i32){unsafe{putchar(code);}}
pub struct Mark{pub code:i32,}
impl Drop for Mark{fn drop(self~) {emit(self.code);}}
pub enum Fault{NoMemory,Cancelled,}
pub struct Event{mark:Mark,bytes:Vec<u8>,pub code:i32,}
pub struct Reply{mark:Mark,bytes:Vec<u8>,pub code:i32,}
pub enum Packet{Empty,Data(Event),}
pub struct Meta{pub packet:Packet,}
pub fn prepare(label:i32,code:i32,cancel:bool)->Event!Fault{
    let mark=Mark{code:label};
    let bytes=Vec.new();
    if !bytes.reserve(1){return .err(Fault.NoMemory);}
    bytes.push(85u8);
    if cancel{return .err(Fault.Cancelled);}
    return Event{mark:mark,bytes:bytes,code:code};
}
pub fn reply(event:Event,add:i32)->Reply{
    return Reply{mark:event.mark,bytes:event.bytes,code:event.code+add};
}
pub fn render(reply:Reply,want:i32)->i32{
    emit(82);
    if reply.bytes.len()!=1{return 2;}
    let view=reply.bytes.as_slice();
    if view[0]!=85u8{return 3;}
    return reply.code-want;
}
pub fn marker(label:i32)->#Fn^(i32)->i32{
    let mark=Mark{code:label};
    return move(value:i32)->i32=>{emit(mark.code+32);return value+mark.code;};
}
