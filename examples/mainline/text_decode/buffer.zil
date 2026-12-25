pub fn append(buffer:Vec<u8>,byte:u8)->bool {
    let length=buffer.len();
    let capacity=buffer.capacity();
    if length==capacity{
        var next:i64=8;
        if capacity>0{next=capacity*2;}
        if !buffer.reserve(next){return false;}
    }
    return buffer.push(byte);
}
