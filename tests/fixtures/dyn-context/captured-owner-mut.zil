struct Context<@a>{leaf:i32^a,}
struct Provider<@a>{pointer:i32^a,count:i32,}
trait Counter{fn step(self:Self~)->i32;}
impl<@a> Counter for Provider<@a>{
    fn step(self:Self~)->i32{self.count+=1;return self.count+self.pointer.*;}
}
fn keep<F:Fn~()->i32>(input:F)->F{return input;}
fn run<@a>(data:i32^a)->i32{
    box_new::<dyn Counter,Context<@a>>(Provider::<@a>{pointer:data,count:0}) match {
        .err(_)=>{return 99;},
        .ok(owner)=>{
            var current=owner;
            var callback=keep(move()=>current.step());
            return callback()+callback();
        }
    };
}
fn main()->i32{let data=20;return run(data^)-43;}
