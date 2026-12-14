extern "C" fn getchar()->i32;
extern "C" fn putchar(code:i32)->i32;
fn read()->i32{unsafe{return getchar()}}
fn emit(code:i32){unsafe{putchar(code)}}
struct Mark{code:i32}
impl Drop for Mark{fn drop(self~){emit(self.code)}}
struct Leaf{mark:Mark;bytes:Vec<u8>}
fn make_flat(fail:bool)->Leaf!void{
    let mark=Mark{code:65}
    var bytes:Vec<u8>=Vec.new()
    if !bytes.reserve(1){return ()}
    if fail{return ()}
    bytes.push(7u8)
    return Leaf{mark:mark,bytes:bytes}
}
fn main()->i32!void{
    let input=read()
    emit(83)
    let result=make_flat(input==49)
    let held=result!
    let second=result!
    emit(82)
    return 0
}
