struct Tag<@s>{p:i64^s,}
fn mark(trace:i32~,digit:i32)->i32{trace.**=10;trace.*+=digit;return 0;}
fn helper<@s,F:Fn^(Tag<@s>^)->i32>(a:i32,x:Tag<@s>^,b:i32,f:F^,c:i32)->i32{return f(x)+a+b+c;}
fn apply<@s>(seed:Tag<@s>^)->i32{var trace=0;let f=(p:Tag<@s>^)->i32=>i32(p.p.*+seed.p.*);let result=helper(mark(trace~,1),seed,mark(trace~,2),f^,mark(trace~,3));if trace!=123{return 0;}return result;}
fn setup<@s>(x:i64^s)->i32{let tag:Tag<@s>=Tag::<@s>{p:x};return apply(tag^);}fn main()->i32{let x:i64=21;return setup(x^);}
