struct Context<@a>{text:[u8]^a,}
struct Provider<@a>{text:[u8]^a,}
trait Text<@a>{fn text(self:Self^)->[u8]^a;}
impl<@a> Text<@a> for Provider<@a>{fn text(self:Self^)->[u8]^a{return self.text;}}
fn feedback<@a>(seed:[u8]^a,flag:bool)->[u8]^a{
    create(seed,flag) match {
        .err(_)=>{return feedback(seed,flag);},
        .ok(owner)=>{return owner.text();}
    };
}
fn create<@a>(seed:[u8]^a,flag:bool)->Box<dyn Text<@a>,Context<@a>>!DynCreateError{
    let cb=(pick:bool)=>{if pick{return "abc";};return "abc";};
    let text=cb(flag);
    return box_new::<dyn Text<@a>,Context<@a>>(Provider::<@a>{text:text});
}
fn main()->i32{let text=feedback("xyz",true);return i32(text[0])-97;}
