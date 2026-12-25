pub fn wrap<F:Fn^(i32)->i32>(f:F,bias:i32)->#Fn^(i32)->i32 {
    return move (x:i32)=>f(x)+bias;
}
pub fn once<F:Fn(i32)->i32>(f:F)->#Fn(i32)->i32 {
    return move (x:i32)=>f(x);
}
pub fn mutable<F:Fn~(i32)->i32>(f:F)->#Fn~(i32)->i32 {
    var inner=f;
    return move (x:i32)=>inner(x);
}
