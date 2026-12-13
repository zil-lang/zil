struct Tag<@s>{p:i64^s}
resource Mark{n:i32}
fn helper<@s,F:FnOnce(Tag<@s>^)->i32>(f:F,x:Tag<@s>^)->i32{let value=f(x);let spare=0;return value+spare}
fn apply<@s>(left:Tag<@s>^)->i32{let mark=Mark{n:1};let f=move(p:Tag<@s>^)->i32=>{let taken=give mark;return i32(p.p.*+left.p.*)+taken.n-1};let value=helper(f,left);let spare=0;return value+spare}
fn setup<@s>(x:i64^s)->i32{let tag:Tag<@s>=Tag::<@s>{p:x};return apply(tag^)}fn main()->i32{let x:i64=21;return setup(x^)}
