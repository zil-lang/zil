struct Phantom<@a,T:Copy,#N:i32>{n:i32,}
fn make<T:Copy,#N:i32,@a>(marker:Type)->Phantom<@a, T, N>{return Phantom::<@a, T, N>{n:N};}
fn relay<@b,#M:i32,U:Copy>(marker:Type)->Phantom<@b, U, M>{return make::<U, M, @b>(marker);}
fn bad<T:Copy,#N:i32,@a,@b>(marker:Type)->Phantom<@a, T, N>{return make::<T, N, @b>(marker);}
fn result<@s>(p:i32^s)->i32{let value:Phantom<@s, i32, 42>=#(bad::<i32, 42, @s, @s>(i32));return value.n;}
fn main()->i32{let n=0;return result(n^);}
