import std.meta as meta;
struct Phantom<@s>{n:i32,}
struct Data{n:i32,}
fn scalar(marker:Type,n:i32)->i32{return n;}
struct Reader {
    fn result<@s>(self:Self,p:i32^s)->i32{
        let value:Phantom<@s>=#(Phantom::<@s>{n:scalar(meta.field_type(meta.field(Data,"n")),42)});
        return value.n;
    }
}
fn main()->i32{let n=0;let reader=Reader{};return reader.result(n^);}
