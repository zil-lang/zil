extern "C" fn getchar()->i32;
extern "C" fn putchar(code:i32)->i32;
pub fn read()->i32{unsafe{return getchar();}}
pub fn emit(code:i32){unsafe{putchar(code);}}
pub struct Mark{pub code:i32,}
impl Drop for Mark{fn drop(self~) {emit(self.code);}}
pub enum Fault{NoMemory,Cancelled,}
pub struct Leaf{mark:Mark,bytes:Vec<u8>,pub code:i32,}
pub struct Items{values:Vec<Leaf>,}
pub enum Packet{Empty,Stored(Items),}
pub struct FaultData{pub packet:Packet,}
pub fn prepare(base:i32,cancel:bool)->Items!Fault{
    let values:Vec<Leaf>=Vec.new();
    if !values.reserve(2){return .err(Fault.NoMemory);}
    for i in 0..2{
        let mark=Mark{code:base+i};
        let bytes=Vec.new();
        if !bytes.reserve(1){return .err(Fault.NoMemory);}
        bytes.push(85u8);
        values.push(Leaf{mark:mark,bytes:bytes,code:85});
    }
    if cancel{return .err(Fault.Cancelled);}
    return Items{values:values};
}
pub fn checked(items:Items)->Items{
    if items.values.len()!=2{emit(88);}
    for i in 0..2{
        let leaf=items.values.at(i64(i));
        if leaf.code!=85{emit(88);}
    }
    return items;
}
pub fn marker(label:i32)->#Fn^(i32)->i32{
    let mark=Mark{code:label};
    return move(value:i32)->i32=>{emit(mark.code+32);return value+mark.code;};
}
