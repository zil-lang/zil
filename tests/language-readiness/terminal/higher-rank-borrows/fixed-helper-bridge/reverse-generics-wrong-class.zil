struct Tag<@s>{p:i64^s,}
fn helper<@b,F:Fn^(Tag<@a>^)->i32,@a>(f:F^,other:Tag<@b>^,x:Tag<@a>^)->i32{return f(other);}
fn apply<@s>(seed:Tag<@s>^)->i32{let f=(p:Tag<@s>^)->i32=>i32(p.p.*+seed.p.*);return helper(f^,seed,seed);}
fn setup<@s>(x:i64^s)->i32{let tag:Tag<@s>=Tag::<@s>{p:x};return apply(tag^);}fn main()->i32{let x:i64=21;return setup(x^);}
