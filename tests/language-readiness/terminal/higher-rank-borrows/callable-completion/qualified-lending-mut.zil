struct Tag<@s>{p:i64^s,}
fn peek<@s,@env,F:Fn~(Tag<@s>^)->i32^>(f:F~env,x:Tag<@s>^)->i32^env{return f(x);}
fn counter<@s>(left:Tag<@s>^)->i32{
    var value=3;
    var f=move(p:Tag<@s>^)=>{let observed=p.p.*+left.p.*;observed;value+=1;return value^;};
    let a=peek(f~,left);
    let old=a.*;
    let b=peek(f~,left);
    return old+b.*;
}
fn setup<@s>(x:i64^s)->i32{let tag:Tag<@s>=Tag::<@s>{p:x};return counter(tag^);}
fn main()->i32{let x:i64=21;return setup(x^)-9;}
