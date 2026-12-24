struct Tag<@s>{p:i64^s,}
fn all<@s,F:Fn^(Tag<@s>^)->i32>(a:F^,b:F^,c:F^,x:Tag<@s>^)->i32{return a(x)+b(x)+c(x);}
fn all_mut<@s,F:Fn~(Tag<@s>^)->i32>(a:F~,b:F~,c:F~,x:Tag<@s>^)->i32{return a(x)+b(x)+c(x);}
fn all_once<@s,F:Fn^(Tag<@s>^)->i32>(a:F,b:F,c:F,x:Tag<@s>^)->i32{return a(x)+b(x)+c(x);}
fn apply<@s>(left:Tag<@s>^)->i32{
    let a=move(p:Tag<@s>^)->i32=>i32(p.p.*+left.p.*);
    let b=a;
    let c=a;
    var count=0;
    var d=move(p:Tag<@s>^)->i32=>{let seen=p.p.*+left.p.*;seen;count=count+1;return count;};
    var e=d;
    var f=d;
    return all_once(a,b,c,left)+all(a^,b^,c^,left)+all(a^,a^,a^,left)+all_mut(d~,e~,f~,left)+all_mut(d~,e~,f~,left);
}
fn setup<@s>(x:i64^s)->i32{let tag:Tag<@s>=Tag.<@s>{p:x};return apply(tag^);}
fn main()->i32{let x:i64=21;return setup(x^)-387;}
