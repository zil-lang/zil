struct First<@a,T:Copy,#N:i32>{n:i32,}
struct Second<@a,T:Copy,#N:i32>{n:i32,}
fn make<T:Copy,#N:i32,@a>(marker:Type)->Second<@a, T, N>{return Second::<@a, T, N>{n:N};}
fn relay<T:Copy,#N:i32,@a>(marker:Type)->First<@a, T, N>{return make::<T, N, @a>(marker);}
fn result<@a>(x:i32^a)->i32{let value:First<@a, i32, 42>=#(relay::<i32, 42, @a>(i32));return value.n;}
fn main()->i32{let n=0;return result(n^);}
