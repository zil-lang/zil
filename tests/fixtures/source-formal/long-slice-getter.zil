struct Context<@a>{text:[u8]^a}
struct Provider<@a>{text:[u8]^a}
trait Text<@a>{fn text(self:Self^)->[u8]^a;}
impl<@a> Text<@a> for Provider<@a>{fn text(self:Self^)->[u8]^a{return self.text}}
fn create<@a>(text:[u8]^a)->OwnedDyn<dyn Text<@a>,Context<@a>>!DynCreateError{
    return owned_dyn::<dyn Text<@a>,Context<@a>>(Provider::<@a>{text:text});
}
fn inspect<@a>(owner:OwnedDyn<dyn Text<@a>,Context<@a>>^)->i32{
    let text=owner.text();
    return i32(text[0])-97;
}
fn main()->i32{
    match create("abc"){
        .err(_)=>{return 99},
        .ok(owner)=>{return inspect(owner^)}
    }
}
