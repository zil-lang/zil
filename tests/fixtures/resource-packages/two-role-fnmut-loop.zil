extern "C" fn putchar(code:i32)->i32;
struct Tag<@s>{p:i64^s,}
fn dispatch<@s,F:Fn~(Tag<@s>^)->i32,G:Fn~(Tag<@s>^)->i32>(f:F~,g:G~,x:Tag<@s>^,count:i32)->i32{
    var sum=0;
    var index=0;
    while index<count{
        sum+=f(x);
        sum+=g(x);
        index+=1;
    }
    return sum;
}
fn apply<@s>(left:Tag<@s>^)->i32{
    var first=1;
    var second=10;
    var f=move(p:Tag<@s>^)->i32=>{first+=1;return first+i32(p.p.*+left.p.*)-42;};
    var g=move(p:Tag<@s>^)->i32=>{second+=1;return second+i32(p.p.*+left.p.*)-42;};
    return dispatch(f~,g~,left,3);
}
fn setup<@s>(x:i64^s)->i32{let tag:Tag<@s>=Tag::<@s>{p:x};return apply(tag^);}
fn main()->i32{let x:i64=21;let n=setup(x^);unsafe{putchar(48+n/10);putchar(48+n%10);putchar(10);}return 0;}
