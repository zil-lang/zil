
struct Holder<@a>{pointer:i32^a,}
fn hold<@a>(pointer:i32^a)->Holder<@a>{return Holder::<@a>{pointer:pointer};}
fn make<@a>(holder:Holder<@a>^)->#Fn^()->i32{let pointer=holder.pointer;return move()=>pointer.*;}
fn main()->i32{let n=41;let holder=hold(n^);let f=make(holder^);return f()-41;}
