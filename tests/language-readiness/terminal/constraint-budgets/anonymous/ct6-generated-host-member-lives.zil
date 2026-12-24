import std.syntax as syntax;
struct Pair<@a,@b>{n:i32,}
#emit quote<ItemList>{
    struct $(syntax.export("Host"))<@h>{
        fn make<@m>()->Pair<@h,@m>{return Pair::<@h,@m>{n:42}}
    }
};
fn result<@a,@b>(pa:i32^a,pb:i32^b)->i32{
    let value:Pair<@a, @b>=#(Host::<@a>.make::<@b>());
    return value.n;
}
fn main()->i32{let a=0;let b=0;return result(a^,b^);}
