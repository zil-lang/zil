fn identity<@a>(p:i64~a)->i64~a{return p;}
fn invoke(f:for<@a> fn(i64~a)->i64~a,p:i64~)->i64~{
    return f(p);
}
fn result()->i64{
    let f:for<@a> fn(i64~a)->i64~a=identity;
    let copy=f;
    var first:i64=40;
    let p=invoke(copy,first~);
    p.*=p.*+2;
    return first;
}
