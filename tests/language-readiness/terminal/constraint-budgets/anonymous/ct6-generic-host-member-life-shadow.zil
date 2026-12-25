struct Pair<@a,@b>{n:i32,}
struct Host<@s>{
    fn make<@s>()->Pair<@s, @s>{return Pair::<@s, @s>{n:42};}
}
fn result<@a,@b>(pa:i32^a,pb:i32^b)->i32{
    let value:Pair<@b, @b>=#(Host::<@a>.make::<@b>());
    return value.n;
}
fn main()->i32{let a=0;let b=0;return result(a^,b^);}
