struct Phantom<@a,T:Copy,#N:i32>{n:i32,}
struct Maker<@h,X:Copy,#M:i32>{
    fn make()->Type{return Phantom::<@h, X, M>;}
}
fn choose<@s>()->Type{return Maker::<@s, bool, 42>.make();}
fn result<@s>(p:i32^s)->i32{
    let value:#(choose::<@s>())=Phantom::<@s, bool, 42>{n:42};
    return value.n;
}
fn main()->i32{let n=0;return result(n^);}
