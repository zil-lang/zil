import a;
pub struct Second{data:Vec<u8>,pub n:i32,pub extra:i32,}
impl a.Read for Second{fn read(self:Self^)->i32{return self.extra;}}
pub fn second()->Box<dyn a.Read>!DynCreateError{
    return box_new::<dyn a.Read>(Second{data:Vec.new(),n:17,extra:19});
}
