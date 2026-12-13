package Job<@b>{manages bytes:ByteBuffer;items:[i32^b;2]}
fn make<@b>(first:i32^b,second:i32^b)->Job<@b>{
    var bytes=bytes_new()
    return Job::<@b>{bytes:give bytes,items:[first,second]}
}
fn identity<@a,@b>(input:Job<@b>^a)->Job<@b>^a{return input}
fn relay<@b>(job:Job<@b>)->Job<@b>{return job}
fn main()->i32{
    var first=7
    var second=9
    let job=relay(make(first^,second^))
    let window=identity(job^)
    let pointer=window.items[1]
    first=11
    return pointer.*-9
}
