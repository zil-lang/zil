extern "C" fn putchar(code:i32)->i32;
pub fn emit(code:i32){unsafe{putchar(code);}}
struct Marker{code:i32,}
impl Drop for Marker{fn drop(self~) {emit(self.code);}}
pub struct Item{payload:Vec<u8>,marker:Marker,pub tag:i32,}
pub struct Reply{payload:Vec<u8>,marker:Marker,pub tag:i32,}
pub fn item()->Item!(){
    let bytes=Vec.new();if !bytes.reserve(5){return .err(());}
    return Item{payload:bytes,marker:Marker{code:73},tag:7};
}
pub fn reply(item:Item^,count:i32)->Reply!(){
    let bytes=Vec.new();if !bytes.reserve(7){return .err(());}
    return Reply{payload:bytes,marker:Marker{code:65+count},tag:item.tag+count};
}
