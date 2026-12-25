struct Tag<@s>{p:i64^s,}
fn peek<@s,@env,F:Fn^(Tag<@s>^)->i32^>(f:F^env,x:Tag<@s>^)->i32^env{return f(x);}
fn apply<@s>(left:Tag<@s>^)->i32{
    let first_value=17;
    let second_value=25;
    var first=move(p:Tag<@s>^)=>{let observed=p.p.*+left.p.*;observed;return first_value^;};
    let second=move(p:Tag<@s>^)=>{let observed=p.p.*+left.p.*;observed;return second_value^;};
    let a=peek(first^,left);
    let b=peek(second^,left);
    first=first;
    return a.*+b.*;
}
fn setup<@s>(x:i64^s)->i32{let tag:Tag<@s>=Tag::<@s>{p:x};return apply(tag^);}
fn main()->i32{let x:i64=21;return setup(x^)-42;}
