struct SliceIter<@s,T:Copy>{slice:[T]^s,index:i64,}
fn iter<@s,T:Copy>(slice:[T]^s)->SliceIter<@s, T>{return SliceIter::<@s, T>{slice:slice,index:0};}
impl<@s,T:Copy> SliceIter<@s, T>{
    fn next(self:Self~)->Option<T^s>{
        if self.index==self.slice.len(){return Option::<T^s>.None();}
        let index=self.index;
        self.index+=1;
        return Option::<T^s>.Some(self.slice[index]^);
    }
}
fn result()->i64{
    let values:[i64;3]=[10,20,12];
    var cursor=iter(values[..]^);
    let first=cursor.next();
    let second=cursor.next();
    let third=cursor.next();
    let last=cursor.next();
    first match {
        Option.Some(a)=>{second match {
            Option.Some(b)=>{third match {
                Option.Some(c)=>{last match {
                    Option.None()=>{return a.*+b.*+c.*;},
                    Option.Some(_)=>{return 0;}
                }},
                Option.None()=>{return 0;}
            }},
            Option.None()=>{return 0;}
        }},
        Option.None()=>{return 0;}
    };
}
