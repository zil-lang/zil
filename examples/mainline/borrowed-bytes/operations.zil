import model;

pub fn make()->Vec<u8>{return Vec.new();}
fn read_inner(buffer:Vec<u8>)->i32{return i32(buffer.len());}
pub fn read(buffer:Vec<u8>)->i32{return read_inner(buffer);}
fn clear_inner(buffer:Vec<u8>)->bool{return bytes_truncate(buffer,0);}
pub fn clear(buffer:Vec<u8>)->bool{return clear_inner(buffer);}
pub fn consume(buffer:Vec<u8>){}

pub fn append(buffer:Vec<u8>)->i32!bool{
    let old_length=buffer.len();
    let old_capacity=buffer.capacity();
    var old_last=0;
    if old_length>0{old_last=i32(buffer.as_slice()[old_length-1]);};
    if !buffer.reserve(old_length+1){
        if buffer.len()!=old_length||buffer.capacity()!=old_capacity{model.emit(88);};
        if old_length>0{
            if i32(buffer.as_slice()[old_length-1])!=old_last{model.emit(89);}
        };
        return .err(true);
    };
    if !buffer.push(u8(66+old_length)){return .err(true);};
    let length=i32(buffer.len());
    model.emit(48+length);
    return length;
}
