struct Tag<@s>{p:i64^s,}
fn helper<@a,@b,F:Fn^(Tag<@b>^)->i32>(f:F^,x:Tag<@a>^,y:Tag<@b>^)->i32{return f(x);}
fn main()->i32{return 0;}
