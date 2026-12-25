struct Phantom<@a,T:Copy,#N:i32>{n:i32,}
struct Maker<X:Copy>{
    fn make<T:Copy,#N:i32,@a>(marker:Type)->Phantom<@a, X, N>{
        return Phantom::<@a, X, N>{n:N};
    }
}
fn result<@s>(p:i32^s)->i32{
    let value:Phantom<@s, bool, 42>=#(Maker::<i32, 42, @s>(i32));
    return value.n;
}
fn main()->i32{let n=0;return result(n^);}
