trait Read{fn read(self:Self^)->i32;}
struct Meta{a:i32,b:i64,}
enum Tag{Zero,Value(i32),}
struct Inner{data:Vec<u8>,pub x:i32,}
struct A{data:Vec<u8>,pub n:i32,}
struct B{data:Vec<u8>,inner:Inner,spare:Vec<u8>,meta:Meta,tag:Tag,pair:(i32,i32),codes:[i32;2],pub n:i32,pub extra:i32,}
impl Read for A{fn read(self:Self^)->i32{return self.n;}}
impl Read for B{fn read(self:Self^)->i32{return self.extra;}}
fn select(which:bool)->Box<dyn Read>!DynCreateError{
    if which{return box_new::<dyn Read>(A{data:Vec.new(),n:11});}
    return box_new::<dyn Read>(B{data:Vec.new(),inner:Inner{data:Vec.new(),x:5},spare:Vec.new(),meta:Meta{a:1,b:2},tag:Tag.Value(4),pair:(3,4),codes:[1,2],n:17,extra:19});
}
fn read_one(which:bool)->i32!DynCreateError{
    let owned=select(which)!;
    return consume(owned);
}
fn consume(owned:Box<dyn Read>)->i32{
    return owned.read();
}
fn main()->i32{
    let left=read_one(true);
    let right=read_one(false);
    var total:i32=0;
    left match {.ok(v)=>{total+=v;},.err(_)=>{return 100;}};
    right match {.ok(v)=>{total+=v;},.err(_)=>{return 100;}};
    return total;
}
