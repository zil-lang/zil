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
fn pick_second<@a,@b>(left:Job<@b>^a,right:Job<@b>^a)->Job<@b>^a{return right;}fn discard<@b>(job:Job<@b>){}fn main()->i32{var ignored=3;var value=7;var spare=0;let left=make(ignored^);let right=make(value^);let window=pick_second(left^,right^);discard(left);ignored=11;spare=11;if window.refs.pointer.*==7{return 0;}return 1;}