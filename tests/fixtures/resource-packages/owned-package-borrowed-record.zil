extern "C" fn putchar(c:i32)->i32;
struct Mark{code:i32,}
impl Drop for Mark{fn drop(self~) {unsafe{putchar(self.code);}}}
struct Refs<@a>{pointer:i32^a,}
struct Job<@a>{bytes:Vec<u8>,mark:Mark,refs:Refs<@a>,}
fn relay<@a>(job:Job<@a>)->Job<@a>{return job;}
fn read<@a>(job:Job<@a>^)->i32{return job.refs.pointer.*;}
fn make<@a>(pointer:i32^a)->Job<@a>{
    var bytes=Vec.new();
    bytes.reserve(1);
    bytes.push(65u8);
    return Job::<@a>{bytes:bytes,mark:Mark{code:82},refs:Refs::<@a>{pointer:pointer}};
}
fn main()->i32{
    var value=7;
    if true{
        let job=make(value^);
        let moved=relay(job);
        if read(moved^)!=7{return 1;}
    }
    value=9;
    if value==9{return 0;}
    return 2;
}
