struct Phantom<@a,T:Copy,#N:i32>{n:i32,}
fn make<T:Copy,#N:i32,@a>(marker:Type)->i32{return N;}
fn forward<T:Copy,#N:i32,@a>(marker:Type)->i32{let intermediate:Phantom<@a, T, N>=Phantom::<@a, T, N>{n:N};let ignored=make::<T, N, @a>(marker);return intermediate.n;}
fn outer<A:Copy,#M:i32,@b>(marker:Type)->i32{return forward::<A, M, @b>(marker);}
fn result<@s>(p:i32^s)->i32{let value=#(outer::<i32, 42, @s>(i32));return value;}
fn main()->i32{let n=0;return result(n^);}
