struct Host<T:Copy,#N:i32,@a>{
    fn identity<T:Copy,#N:i32,@a>(value:T)->T{return value;}
    fn number<T:Copy,#N:i32,@a>()->i32{return N;}
}
fn result<@a,@b>(pa:i32^a,pb:i32^b)->i32{
    let value:bool=#(Host::<i32, 7, @a>.identity::<bool,42,@b>(true));
    let number:i32=#(Host::<i32, 7, @a>.number::<bool,42,@b>());
    if value{return number;}
    return 0;
}
fn main()->i32{let a=0;let b=0;return result(a^,b^);}
