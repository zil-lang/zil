import protocol;
pub struct Item { data:Vec<u8>, pub tag:i64, }
impl protocol.Duplicate for Item {
    fn duplicate(self:Self^)->Self {
        let bytes=Vec.new();
        if bytes.reserve(1) {bytes.push(self.data.as_slice()[0]);}
        return Item{data:bytes,tag:self.tag+1};
    }
    fn try_duplicate(self:Self^,fail:bool)->Self!protocol.Error {
        let bytes=Vec.new();
        if !bytes.reserve(1) {return .err(protocol.Error.Allocation);}
        bytes.push(self.data.as_slice()[0]);
        if fail {return .err(protocol.Error.Requested);}
        return Item{data:bytes,tag:self.tag+2};
    }
}
pub fn make()->Item!protocol.Error {
    let bytes=Vec.new();
    if !bytes.reserve(1) {return .err(protocol.Error.Allocation);}
    bytes.push(65u8);
    return Item{data:bytes,tag:7};
}
pub fn size(value:Item^)->i64 {return value.data.len();}
pub fn byte(value:Item^)->u8 {return value.data.as_slice()[0];}
