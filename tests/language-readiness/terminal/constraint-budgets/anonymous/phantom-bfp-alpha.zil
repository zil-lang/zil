struct Phantom<T:Copy>{n:i32,}
type First=for<@a> for<@b> fn(i32^a,i32^b)->i32^a;
type Alpha=for<@y> for<@x> fn(i32^x,i32^y)->i32^x;
type Second=for<@a> for<@b> fn(i32^a,i32^b)->i32^b;
fn choose(t:Type)->Phantom<First>{return Phantom::<First>{n:42};}
fn result()->i32{let value:Phantom<Alpha>=#(choose(i32));return value.n;}
