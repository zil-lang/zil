struct Tag<@s>{p:i64^s,}
fn peek<@s,@env,F:Fn^(Tag<@s>^)->i32^>(f:F^env,x:Tag<@s>^)->i32^env{return f(x);}
fn apply<@s>(left:Tag<@s>^)->i32{
    let zero=0;
    var saved=zero^;
    if true {
        let value=42;
        let first=move(p:Tag<@s>^)=>{let observed=p.p.*+left.p.*;observed;return value^;};
        saved=peek(first^,left);
    }
    return saved.*;
}
fn setup<@s>(x:i64^s)->i32{let tag:Tag<@s>=Tag::<@s>{p:x};return apply(tag^);}
fn main()->i32{let x:i64=21;return setup(x^)-42;}
