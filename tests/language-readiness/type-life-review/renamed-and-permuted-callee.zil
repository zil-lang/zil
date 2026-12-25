fn select<T:Copy,@a,@b>(later:T^b,earlier:T^a)->T^a{return earlier;}
fn forward<@b,U:Copy,@a>(first:U^b,second:U^a)->U^b{return select(second,first);}
fn main()->i32{
    var first:i32=40;
    var second:i32=2;
    let selected=forward::<i32>(first^,second^);
    second=9;
    return selected.*+second-49;
}
