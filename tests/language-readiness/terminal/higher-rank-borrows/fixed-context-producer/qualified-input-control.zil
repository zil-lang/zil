struct Tag<@s>{p:i64^s,}
fn apply<@s>(left:Tag<@s>^)->i32{return i32(left.p.*+left.p.*);}
fn setup<@s>(x:i64^s)->i32{let tag:Tag<@s>=Tag::<@s>{p:x};return apply(tag^);}
fn main()->i32{let x:i64=21;return setup(x^);}
