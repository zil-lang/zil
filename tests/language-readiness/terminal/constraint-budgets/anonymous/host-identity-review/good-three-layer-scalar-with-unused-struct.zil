struct Phantom<@a,T:Copy,#N:i32>{n:i32,}
fn make<T:Copy,#N:i32,@a>(marker:Type)->i32{return N;}
fn middle<@b,#M:i32,U:Copy>(marker:Type)->i32{return make::<U, M, @b>(marker);}
fn forward<#N:i32,@a,T:Copy>(marker:Type)->i32{return middle::<@a, N, T>(marker);}
fn result<@s>(p:i32^s)->i32{return #(forward::<42, @s, i32>(i32));}
fn main()->i32{let n=0;return result(n^);}
