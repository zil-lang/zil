struct Tag<@s>{p:i64^s,}
fn apply<@a,@b>(left:Tag<@a>^,right:Tag<@b>^)->i32{var count=0;var f=(p:Tag<@a>^)->i32=>{count+=1;return i32(p.p.*+left.p.*)+count-1;};return f(right);}
fn setup<@a,@b>(x:i64^a,y:i64^b)->i32{let left:Tag<@a>=Tag::<@a>{p:x};let right:Tag<@b>=Tag::<@b>{p:y};return apply(left^,right^);}fn main()->i32{let x:i64=21;let y:i64=21;return setup(x^,y^);}
