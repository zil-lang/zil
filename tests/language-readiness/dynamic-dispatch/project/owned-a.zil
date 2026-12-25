pub trait Read{fn read(self:Self^)->i32;}
pub struct First{data:Vec<u8>,pub n:i32,}
impl Read for First{fn read(self:Self^)->i32{return self.n;}}
pub fn first()->Box<dyn Read>!DynCreateError{
    return box_new::<dyn Read>(First{data:Vec.new(),n:11});
}
pub fn read_owned(owned:Box<dyn Read>)->i32{
    return owned.read();
}
