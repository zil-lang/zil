trait Read{fn read(self:Self^)->i32;}
struct A{data:Vec<u8>,pub n:i32,}
impl Read for A{fn read(self:Self^)->i32{return self.n;}}
fn build()->Box<dyn Read>!DynCreateError{
    let data=Vec.new();
    data.reserve(64);
    return box_new::<dyn Read>(A{data:data,n:41});
}
fn read_one()->i32!DynCreateError{
    let owner=build()!;
    return owner.read();
}
fn main()->i32{
    let made=read_one();
    made match {
        .ok(value)=>{return value;},
        .err(_)=>{return 77;}
    };
}
