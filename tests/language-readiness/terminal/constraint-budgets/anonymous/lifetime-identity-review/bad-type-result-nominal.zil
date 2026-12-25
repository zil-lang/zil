struct First{n:i32,}
struct Second{n:i32,}
fn choose<T:Copy,#N:i32,@a>(marker:Type)->Type{return T;}
fn relay<@b,#M:i32,U:Copy>(marker:Type)->Type{return choose::<U, M, @b>(marker);}
fn result<@a>(x:i32^a)->i32{let value:#(relay::<@a, 7, First>(i32))=Second{n:42};return value.n;}
fn main()->i32{let n=0;return result(n^);}
