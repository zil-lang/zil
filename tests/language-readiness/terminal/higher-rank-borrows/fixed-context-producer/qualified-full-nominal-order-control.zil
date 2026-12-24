struct Tag<T:Copy,#N:usize,@s>{p:T^s,}
fn apply<@s>(left:Tag<i64, 3usize, @s>^)->i32{return i32(left.p.*+left.p.*);}
fn setup<@s>(x:i64^s)->i32{let tag:Tag<i64, 3usize, @s>=Tag::<i64, 3usize, @s>{p:x};return apply(tag^);}
fn main()->i32{let x:i64=21;return setup(x^);}
