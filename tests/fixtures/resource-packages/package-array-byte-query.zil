struct Job<@b>{bytes:Vec<u8>,items:[i32^b;2],}
fn make<@b>(first:i32^b,second:i32^b)->Job<@b>{
    var bytes=Vec.new();bytes.reserve(8);bytes.push(65u8);bytes.push(66u8);
    return Job::<@b>{bytes:bytes,items:[first,second]};
}
fn identity<@a,@b>(input:Job<@b>^a)->Job<@b>^a{return input;}
fn relay<@b>(job:Job<@b>)->Job<@b>{return job;}
fn main()->i32{
    var first=7;
    var second=9;
    let job=relay(make(first^,second^));
    let window=identity(job^);
    let description=window.bytes;let length=description.len();let capacity=description.capacity();let pointer=window.items[1];
    first=11;
    if length==2 && capacity>=8 && pointer.*==9{return 0;}return 1;
}
