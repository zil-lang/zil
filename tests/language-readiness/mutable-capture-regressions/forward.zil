fn forward<@a>(p:i64~a)->i64~a{return p;}
fn result()->i64{
    var x:i64=40;
    let p=forward(x~);
    p.*=p.*+2;
    return x;
}
