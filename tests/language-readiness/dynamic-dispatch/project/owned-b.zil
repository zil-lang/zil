import a;
pub package Second{manages data:ByteBuffer;pub n:i32;pub extra:i32}
impl a.Read for Second{fn read(self:Self^)->i32{return self.extra}}
pub fn second()->OwnedDyn<dyn a.Read>!DynCreateError{
    return owned_dyn::<dyn a.Read>(Second{data:bytes_new(),n:17,extra:19})
}
