import std.syntax as syntax;
struct Phantom<@s>{n:i32,}
fn scalar(t:Type,n:i32)->i32{return n;}
#emit quote<ItemList>{
    struct $(syntax.export("Reader")) {
        fn result<@s>(self:Self,p:i32^s)->i32 {
            let value=#(Phantom::<@s>{n:scalar(i32,42)});
            return value.n
        }
    }
};
fn main()->i32{let n=0;let reader=Reader{};return reader.result(n^);}
