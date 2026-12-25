struct Phantom<@s>{n:i32,}
fn scalar(marker:Type,n:i32)->i32{return n;}
fn result<@s>(p:i32^s)->i32^s{
    let value:Phantom<@s>=#(Phantom::<@s>{n:scalar(i32,42)});
    return value.n^;
}
fn main()->i32{let n=0;return result(n^).*;}
