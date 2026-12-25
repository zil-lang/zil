struct Tag<@s>{p:i64^s,}
fn apply<@s>(left:Tag<@s>^)->i32{var count=0;var f=move(p:Tag<@s>^)->i32=>{count+=1;return i32(p.p.*+left.p.*)+count-1;};return f(left);}
fn setup<@s>(x:i64^s)->i32{let tag:Tag<@s>=Tag::<@s>{p:x};return apply(tag^);}fn main()->i32{let x:i64=21;return setup(x^);}
