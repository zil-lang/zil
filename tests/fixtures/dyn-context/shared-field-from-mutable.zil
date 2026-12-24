struct Pair{left:i32,right:i32,}
struct Context<@a>{leaf:i32^a,}
struct Provider<@a>{pointer:i32^a,}
trait Read{fn read(self:Self^)->i32;}
impl<@a> Read for Provider<@a>{fn read(self:Self^)->i32{return self.pointer.*;}}
fn create<@a>(value:Pair~a)->Box<dyn Read,Context<@a>>!DynCreateError{
    return box_new::<dyn Read,Context<@a>>(Provider::<@a>{pointer:value.left^});
}
fn run<@a>(value:Pair~a)->i32{
    create(value) match {.err(_)=>{return 99;},.ok(owner)=>{return owner.read();}};
}
fn main()->i32{var value=Pair{left:42,right:99};return run(value~)-42;}
