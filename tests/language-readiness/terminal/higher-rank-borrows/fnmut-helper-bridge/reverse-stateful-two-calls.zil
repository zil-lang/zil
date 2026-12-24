struct Tag<@s>{p:i64^s,}
fn helper<@spare,F:Fn~(Tag<@s>^)->i32,@s>(x:Tag<@s>^,f:F~)->i32{return f(x);}
fn apply<@s>(seed:Tag<@s>^)->i32{var count=0;var f=move(p:Tag<@s>^)->i32=>{count+=1;return i32(p.p.*+seed.p.*)+count-1;};let first=helper(seed,f~);let second=helper(seed,f~);if first!=42{return -1;}if second!=43{return -2;}return first*100+second;}
fn setup<@s>(x:i64^s)->i32{let tag:Tag<@s>=Tag::<@s>{p:x};return apply(tag^);}fn main()->i32{let x:i64=21;return setup(x^);}
