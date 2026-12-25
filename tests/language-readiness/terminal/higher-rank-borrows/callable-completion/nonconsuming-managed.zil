extern "C" fn putchar(code:i32)->i32;
struct Tag<@s>{p:i64^s,}
struct Mark{code:i32,n:i32,}
impl Drop for Mark{fn drop(self~) {unsafe{putchar(self.code);}}}
fn twice<@s,F:Fn^(Tag<@s>^)->i32>(f:F^,x:Tag<@s>^)->i32{return f(x)+f(x);}
fn twice_mut<@s,F:Fn~(Tag<@s>^)->i32>(f:F~,x:Tag<@s>^)->i32{return f(x)+f(x);}
fn peek_mut<@s,@env,F:Fn~(Tag<@s>^)->i32^>(f:F~env,x:Tag<@s>^)->i32^env{return f(x);}
fn shared<@s>(left:Tag<@s>^)->i32{
    let mark=Mark{code:65,n:7};
    let f=move(p:Tag<@s>^)->i32=>{let observed=p.p.*+left.p.*;observed;return mark.n;};
    return twice(f^,left);
}
fn exclusive<@s>(left:Tag<@s>^)->i32{
    let mark=Mark{code:66,n:7};
    var value=0;
    var f=move(p:Tag<@s>^)->i32=>{let observed=p.p.*+left.p.*;observed;value=value+1;return mark.n+value;};
    return twice_mut(f~,left);
}
fn lending<@s>(left:Tag<@s>^)->i32{
    let mark=Mark{code:67,n:7};
    var value=0;
    var f=move(p:Tag<@s>^)=>{let observed=p.p.*+left.p.*;observed;value=value+mark.n;return value^;};
    let a=peek_mut(f~,left);
    let old=a.*;
    let b=peek_mut(f~,left);
    return old+b.*;
}
fn setup<@s>(x:i64^s)->i32{let tag:Tag<@s>=Tag::<@s>{p:x};return shared(tag^)+exclusive(tag^)+lending(tag^);}
fn main()->i32{let x:i64=21;let n=setup(x^);unsafe{putchar(48+n/10);putchar(48+n%10);putchar(10);}return 0;}
