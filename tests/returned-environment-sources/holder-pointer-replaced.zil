
struct Holder<@a>{pointer:i32^a,}
fn hold<@a>(pointer:i32^a)->Holder<@a>{return Holder::<@a>{pointer:pointer};}
fn make<@a>(holder:Holder<@a>^)->#Fn^()->i32{let pointer=holder.pointer;return move()=>pointer.*;}
fn main()->i32{var n:i32=41;let other:i32=9;var holder=hold(n^);let f=make(holder^);holder.pointer=other^;return f()-41;}