struct Phantom<@a,T:Copy,#N:i32>{n:i32,}
struct Tag<@a>{n:i32,}
fn scalar(marker:Type,n:i32)->i32{return n;}
struct Maker {
    fn make<T:Copy,#N:i32,@a>(marker:Type)->Phantom<@a, T, N>{return Phantom::<@a, T, N>{n:N};}
    fn read<@b>(self:Self,p:i32^b)->i32{
        let value:Tag<@b>=#(Tag::<@b>{n:scalar(i32,7)});
        return value.n;
    }
}
fn result<@s>(p:i32^s)->i32{
    let value:Phantom<@s, i32, 35>=#(Maker.make::<i32, 35, @s>(i32));
    let maker=Maker{};
    return value.n+maker.read(p);
}
fn main()->i32{let n=0;return result(n^);}
