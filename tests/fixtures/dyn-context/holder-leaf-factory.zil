struct Holder<@a>{pointer:i32^a,}
struct Context<@a>{leaf:i32^a,}
struct Provider<@a>{pointer:i32^a,}
trait Read{fn read(self:Self^)->i32;}
impl<@a> Read for Provider<@a>{fn read(self:Self^)->i32{return self.pointer.*;}}
fn create<@a>(holder:Holder<@a>~)->Box<dyn Read,Context<@a>>!DynCreateError{
    return box_new::<dyn Read,Context<@a>>(Provider::<@a>{pointer:holder.pointer});
}
fn run<@a>(data:i32^a,next:i32^a)->i32{
    var holder=Holder::<@a>{pointer:data};
    create(holder~) match {.err(_)=>{return 99;},.ok(owner)=>{return owner.read();}};
}
fn main()->i32{let first=42;let next=91;return run(first^,next^)-42;}
