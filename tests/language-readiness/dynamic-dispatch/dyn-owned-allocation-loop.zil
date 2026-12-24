trait Read{fn read(self:Self^)->i32;}
struct A{data:Vec<u8>,pub n:i32,}
impl Read for A{fn read(self:Self^)->i32{return self.n;}}
fn main()->i32{
    var index:i32=0;
    while index<400000{
        var data:Vec<u8>=Vec.new();
        let _ = data.reserve(64);
        let made=box_new::<dyn Read>(A{data:data,n:41});
        index+=1;
    }
    return index;
}
