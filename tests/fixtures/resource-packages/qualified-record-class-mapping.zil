struct Refs<@a,@b>{first:i32^a;second:i32^b}
package Job<@a,@b>{manages bytes:ByteBuffer;refs:Refs<@b, @a>}
fn make<@a,@b>(first:i32^a,second:i32^b)->Job<@a, @b>{
    var bytes=bytes_new()
    return Job::<@a, @b>{bytes:give bytes,refs:Refs::<@b, @a>{first:second,second:first}}
}
fn relay<@a,@b>(job:Job<@a, @b>)->Job<@a, @b>{return job}
fn read<@a,@b>(job:Job<@a, @b>^)->i32{return job.refs.first.**10+job.refs.second.*}
fn main()->i32{
    var first=3
    var second=4
    let job=relay(make(first^,second^))
    if read(job^)==43{return 0}
    return 1
}
