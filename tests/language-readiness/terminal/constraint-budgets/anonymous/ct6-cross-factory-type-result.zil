struct Phantom<@a,T:Copy,#N:i32>{n:i32,}
fn make<T:Copy,#N:i32,@a>(marker:Type)->Type{return Phantom::<@a, T, N>;}
fn middle<@b,#M:i32,U:Copy>(marker:Type)->Type{return make::<U, M, @b>(marker);}
fn forward<#N:i32,@a,T:Copy>(marker:Type)->Type{return middle::<@a, N, T>(marker);}
fn result<@s>(p:i32^s)->i32{
    let value:#(forward::<42, @s, i32>(i32))=Phantom::<@s, i32, 42>{n:42};
    return value.n;
}
fn main()->i32{let n=0;return result(n^);}
