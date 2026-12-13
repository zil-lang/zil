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
fn keep<@a>(input:Job<@a>~)->i32{return 7}fn flag()->bool{return false}fn inspect(buffer:ByteBuffer)->i64{return bytes_len(buffer)}fn main()->i32{var value=7;var job=make(value^);let window=job^;let old=window.bytes;let exclusive=job~;let chosen=if flag(){exclusive.bytes}else{exclusive.bytes};let observed=inspect(chosen);return keep(exclusive)-7}