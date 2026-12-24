struct Context<@a>{value:i32^a,}
struct Pointer<@a>{value:i32^a,}
trait Set<@a>{
    fn set(self:Self~,next:i32^a);
    fn read(self:Self^)->i32;
}
impl<@p> Set<@p> for Pointer<@p>{
    fn set(self:Self~,next:i32^p){self.value=next;}
    fn read(self:Self^)->i32{return self.value.*;}
}
fn create<@a>(initial:i32^a)->Box<dyn Set<@a>,Context<@a>>!DynCreateError{
    return box_new::<dyn Set<@a>,Context<@a>>(Pointer::<@a>{value:initial});
}
fn update<@a>(owner:Box<dyn Set<@a>,Context<@a>>~,next:i32^a){
    owner.set(next);
}
fn run<@a>(initial:i32^a,next:i32^a)->i32{
    create(initial) match {
        .err(_)=>{return 42;},
        .ok(value)=>{
            var owner=value;
            let before=owner.read();
            update(owner~,next);
            return before+owner.read();
        }
    };
}
fn main()->i32{
    let first=20;
    let second=22;
    return run(first^,second^)-42;
}
