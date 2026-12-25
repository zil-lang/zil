struct Tag<@s>{p:i64^s,}
fn helper<@s,F:Fn^(Tag<@s>^)->i32>(f:F^,x:Tag<@s>^)->i32{return #(42);}
fn main()->i32{return 0;}
