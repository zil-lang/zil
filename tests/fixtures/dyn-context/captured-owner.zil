struct Context<@a>{leaf:i32^a,}
struct Provider<@a>{pointer:i32^a,}
trait Read{fn read(self:Self^)->i32;}
impl<@a> Read for Provider<@a>{fn read(self:Self^)->i32{return self.pointer.*;}}
fn keep<F:Fn^()->i32>(input:F)->F{return input;}
fn run<@a>(data:i32^a)->i32{
    box_new::<dyn Read,Context<@a>>(Provider::<@a>{pointer:data}) match {
        .err(_)=>{return 99;},
        .ok(owner)=>{
            let callback=keep(move()=>owner.read());
            return callback()+callback();
        }
    };
}
fn main()->i32{let data=42;return run(data^)-84;}
