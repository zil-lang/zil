struct Context<@a>{leaf:i32^a}
struct Provider<@a>{pointer:i32^a}
trait Read{fn read(self:Self^)->i32;}
impl<@a> Read for Provider<@a>{fn read(self:Self^)->i32{return self.pointer.*}}
fn run<@a>(data:i32^a)->i32{
    let items:Vec<Box<dyn Read,Context<@a>>>=Vec.new();
    if !items.reserve(1){return 98}
    match box_new::<dyn Read,Context<@a>>(Provider::<@a>{pointer:data}){
        .err(_)=>{return 99},
        .ok(owner)=>{
            match items.push(owner){.err(_)=>{return 97},.ok(_)=>{}}
            let value=items.at(0);
            return value.read();
        }
    }
}
fn main()->i32{let data=42;return run(data^)-42}
