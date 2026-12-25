struct View<@s>{p:i64^s,}
struct Brand<T,@s>{n:i32,}
fn value<@a,@b>(x:i64^a,y:i64^b)->i32{let brand:Brand<View<@b>, @a>=Brand::<View<@b>, @a>{n:42};return brand.n;}
fn main()->i32{let x:i64=1;let y:i64=2;return value(x^,y^);}
