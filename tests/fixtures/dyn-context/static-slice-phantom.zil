struct Context<@a,@b>{text:[u8]^a}
struct Provider<@a>{text:[u8]^a}
trait Read{fn read(self:Self^)->i32;}
impl<@a> Read for Provider<@a>{fn read(self:Self^)->i32{return i32(self.text[0])}}
fn create<@a,@b>()->OwnedDyn<dyn Read,Context<@a, @b>>!DynCreateError{
    return owned_dyn::<dyn Read,Context<@a, @b>>(Provider::<@a>{text:"abc"})
}
fn main()->i32{match create(){.err(_)=>{return 99},.ok(owner)=>{return owner.read()-97}}}
