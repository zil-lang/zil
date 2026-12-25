pub struct Holder<@a> { pub pointer:i64~a, }
fn make<@a>(pointer:i64~a)->Holder<@a>{
    return Holder::<@a>{pointer:pointer};
}
fn identity<@a,@b>(holder:Holder<@a>~b)->Holder<@a>~b{
    return holder;
}
fn step<@a,@z>(left:Holder<@a>~,right:Holder<@z>~){
    let first=identity(left).pointer;
    first.*=first.*+1;
    let second=identity(right).pointer;
    second.*=second.*+2;
}
fn main()->i32{
    var left:i64=40;
    var right:i64=12;
    if true {
        var a=make(left~);
        var b=make(right~);
        step(a~,b~);
    }
    if left==41 {if right==14{return 0;}}
    return 1;
}
