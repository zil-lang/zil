struct Phantom<@a,T:Copy,#N:i32>{n:i32,}
struct Wrap<T:Copy>{n:i32,}
fn wrap<T:Copy,#N:i32,@a>(marker:Type)->Type{return Wrap::<T>;}
fn result<@s>(p:i32^s)->i32{
    let value:#(wrap::<Phantom<@s, i32, 42>, 42, @s>(i32))=Wrap::<Phantom<@s, i32, 42>>{n:42};
    return value.n;
}
fn main()->i32{let n=0;return result(n^);}
