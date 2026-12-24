extern "C" fn getchar()->i32;
extern "C" fn putchar(n:i32)->i32;
pub fn read()->i32{unsafe{return getchar();}}
pub fn emit(n:i32){unsafe{putchar(n);}}
pub struct Mark{pub code:i32,}
impl Drop for Mark{fn drop(self~) {emit(self.code);}}
pub enum Fault{NoMemory,Cancelled,}
pub struct Event{mark:Mark,payload:Vec<u8>,pub code:i32,}
pub struct Reply{mark:Mark,payload:Vec<u8>,pub code:i32,}
pub enum Packet{Empty,Data(Event),}
pub struct OwnedFault{pub packet:Packet,}
pub struct Leaf{mark:Mark,bytes:Vec<u8>,pub code:i32,}
pub struct Items{values:Vec<Leaf>,}
pub fn prepare(cancel:bool,label:i32,code:i32)->Event!Fault{
    let mark=Mark{code:label};
    let payload=Vec.new();
    if !payload.reserve(1){return .err(Fault.NoMemory);}
    payload.push(85u8);
    if cancel{return .err(Fault.Cancelled);}
    return Event{mark:mark,payload:payload,code:code};
}
pub fn prepare_owned_error()->Event!OwnedFault{
    let mark=Mark{code:65};
    let payload=Vec.new();
    if !payload.reserve(1){return .err(OwnedFault{packet:Packet.Empty});}
    payload.push(85u8);
    return Event{mark:mark,payload:payload,code:41};
}
pub fn reply(event:Event,add:i32)->Reply{
    return Reply{mark:event.mark,payload:event.payload,code:event.code+add};
}
pub fn capture_reply(event:Event,payload:Vec<u8>)->Reply{
    return Reply{mark:event.mark,payload:payload,code:event.code+1};
}
pub fn render_capture(reply:Reply)->i32{
    emit(82);
    if reply.payload.len()!=1{return 2;}
    let view=reply.payload.as_slice();
    if view[0]!=86u8{return 3;}
    return reply.code-42;
}
pub fn render(reply:Reply,want:i32)->i32{
    emit(82);
    if reply.payload.len()!=1{return 2;}
    let view=reply.payload.as_slice();
    if view[0]!=85u8{return 3;}
    return reply.code-want;
}
pub fn packet(packet:Packet)->i32{
    packet match {
        Packet.Empty()=>{emit(69);return 0;}
        Packet.Data(event)=>{return render(reply(event,1),42);}
    };
}
pub fn items()->Items!Fault{
    let values:Vec<Leaf>=Vec.new();
    if !values.reserve(2){return .err(Fault.NoMemory);}
    for i in 0..2{
        let mark=Mark{code:65+i};
        let bytes=Vec.new();
        if !bytes.reserve(1){return .err(Fault.NoMemory);}
        bytes.push(85u8);
        values.push(Leaf{mark:mark,bytes:bytes,code:85});
    }
    return Items{values:values};
}
pub fn render_items(items:Items)->i32{
    emit(82);
    if items.values.len()!=2{return 4;}
    for i in 0..2{
        let leaf=items.values.at(i64(i));
        if leaf.code!=85{return 5;}
    }
    return 0;
}
