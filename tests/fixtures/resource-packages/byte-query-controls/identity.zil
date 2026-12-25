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
fn identity<@a,@b>(input:Job<@b>^a)->Job<@b>^a{return input;}fn main()->i32{var value=7;var spare=0;let job=make(value^);let window=identity(job^);spare=11;if window.bytes.len()==0 && window.refs.pointer.*==7{return 0;}return 1;}