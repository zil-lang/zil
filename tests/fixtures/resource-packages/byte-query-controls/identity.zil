struct Refs<@a>{pointer:i32^a}
package Job<@a>{manages bytes:ByteBuffer;refs:Refs<@a>}
fn make<@a>(pointer:i32^a)->Job<@a>{
    var bytes=bytes_new()
    return Job::<@a>{bytes:give bytes,refs:Refs::<@a>{pointer:pointer}}
}
fn read<@a>(job:Job<@a>^)->i32{
    let child=job.refs^
    return child.pointer.*
}
fn identity<@a,@b>(input:Job<@b>^a)->Job<@b>^a{return input}fn main()->i32{var value=7;var spare=0;let job=make(value^);let window=identity(job^);spare=11;if bytes_len(window.bytes)==0 && window.refs.pointer.*==7{return 0}return 1}