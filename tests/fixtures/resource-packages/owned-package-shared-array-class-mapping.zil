package Pair<@a,@b>{manages bytes:ByteBuffer;left:[i32^a;2];right:[i32^b;2]}
fn make<@a,@b>(first:i32^a,second:i32^b)->Pair<@b, @a>{
    var bytes=bytes_new()
    return Pair::<@b, @a>{bytes:give bytes,left:[second,second],right:[first,first]}
}
fn identity<@w,@a,@b>(input:Pair<@a, @b>^w)->Pair<@a, @b>^w{return input}
fn main()->i32{
    var first=7
    var second=9
    let pair=make(first^,second^)
    let window=identity(pair^)
    let pointer=window.left[1]
    first=11
    return pointer.*-9
}
