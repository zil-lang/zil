struct Refs<@a,@b>{first:i32^a,second:i32^b,}
struct Job<@a,@b>{bytes:Vec<u8>,refs:Refs<@b, @a>,}
fn make<@a,@b>(first:i32^a,second:i32^b)->Job<@a, @b>{
    var bytes=Vec.new();
    return Job::<@a, @b>{bytes:bytes,refs:Refs::<@b, @a>{first:second,second:first}};
}
fn relay<@a,@b>(job:Job<@a, @b>)->Job<@a, @b>{return job;}
fn read<@a,@b>(job:Job<@a, @b>^)->i32{return job.refs.first.**10+job.refs.second.*;}
fn main()->i32{
    var first=3;
    var second=4;
    let job=relay(make(first^,second^));
    if read(job^)==43{return 0;}
    return 1;
}
