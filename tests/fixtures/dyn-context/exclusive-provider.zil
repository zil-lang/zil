struct Context<@a>{leaf:i32~a,}
struct Provider<@a>{pointer:i32~a,}
trait Change{fn step(self:Self~)->i32;}
impl<@a> Change for Provider<@a>{
    fn step(self:Self~)->i32{self.pointer.*+=1;return self.pointer.*;}
}
fn run<@a>(value:i32~a)->i32{
    box_new::<dyn Change,Context<@a>>(Provider::<@a>{pointer:value}) match {
        .err(_)=>{return 99;},
        .ok(value)=>{var owner=value;let first=owner.step();return first+owner.step();}
    };
}
fn main()->i32{var value=41;let result=run(value~);return result+value-128;}
