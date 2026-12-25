struct Pair<@a,@b>{n:i32,}
fn scalar(marker:Type,n:i32)->i32{return n;}
fn result<@a,@b>(pa:i32^a,pb:i32^b)->i32{
    let value:Pair<@a, @b>=#(Pair::<@a, @b>{n:scalar(i32,42)});
    return value.n;
}
fn main()->i32{let a=0;let b=1;return result(a^,b^);}
