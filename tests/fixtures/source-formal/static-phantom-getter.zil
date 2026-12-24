struct Context<@a>{text:[u8]^a,}
struct Provider<@a>{code:i32,}
trait Text<@a>{fn text(self:Self^)->[u8]^a;}
impl<@a> Text<@a> for Provider<@a>{fn text(self:Self^)->[u8]^a{return "abc";}}
fn create<@a>(text:[u8]^a)->Box<dyn Text<@a>,Context<@a>>!DynCreateError{
    return box_new::<dyn Text<@a>,Context<@a>>(Provider::<@a>{code:42});
}
fn inspect<@a>(owner:Box<dyn Text<@a>,Context<@a>>^)->i32{
    let text=owner.text();
    return i32(text[0])-97;
}
fn main()->i32{
    create("unused") match {
        .err(_)=>{return 99;},
        .ok(owner)=>{return inspect(owner^);}
    };
}
