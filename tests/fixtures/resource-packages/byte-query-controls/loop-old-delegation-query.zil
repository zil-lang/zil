struct Refs<@a>{pointer:i32^a,}
struct Job<@a>{bytes:Vec<u8>,refs:Refs<@a>,}
fn make<@a>(pointer:i32^a)->Job<@a>{
    var bytes=Vec.new();
    return Job::<@a>{bytes:bytes,refs:Refs::<@a>{pointer:pointer}};
}
fn read<@a>(job:Job<@a>^)->i32{
    let child=job.refs^;
    return child.pointer.*;
}
fn inspect(buffer:Vec<u8>)->i64{return buffer.len();}fn main()->i32{var value=7;var job=make(value^);var current=job^;var iteration=0;var sum=i64(0);while iteration<2{let description=current.bytes;let exclusive=job~;sum=sum+inspect(description);current=exclusive.*^;iteration=iteration+1;}return i32(sum);}
