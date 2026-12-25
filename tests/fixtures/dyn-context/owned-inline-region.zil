struct Pair{left:i32,right:i32,}
struct Frame{first:Pair,second:Pair,}
struct Context<@a>{leaf:i32^a,}
struct Provider<@a>{pointer:i32^a,}
trait Read{fn read(self:Self^)->i32;}
impl<@a> Read for Provider<@a>{fn read(self:Self^)->i32{return self.pointer.*;}}
fn create<@a>(value:Frame^a)->Box<dyn Read,Context<@a>>!DynCreateError{
    return box_new::<dyn Read,Context<@a>>(Provider::<@a>{pointer:value.first.left^});
}
fn main()->i32{
    let value=Frame{first:Pair{left:42,right:43},second:Pair{left:91,right:92}};
    create(value^) match {.err(_)=>{return 99;},.ok(owner)=>{return owner.read()-42;}};
}
