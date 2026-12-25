fn first<T:Copy,@a>(value:T^a)->T^a{return value;}
fn second<@a,T:Copy>(value:T^a)->T^a{return value;}
fn third<@a,T:Copy,@b>(value:T^a,other:T^b)->T^a{return value;}
fn main()->i32{
    let small:i32=7;
    let wide:i64=11;
    let other:i64=13;
    if first(small^).*!=7{return 1;}
    if first::<i64>(wide^).*!=11{return 2;}
    if second::<i32>(small^).*!=7{return 3;}
    if second(wide^).*!=11{return 4;}
    if third::<i64>(wide^,other^).*!=11{return 5;}
    return 0;
}
