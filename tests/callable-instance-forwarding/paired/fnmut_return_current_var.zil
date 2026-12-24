extern "C" fn putchar(code:i32)->i32;
fn emit(code:i32){trust{putchar(code);}}
struct Mark{code:i32,}
impl Drop for Mark{fn drop(self~) {emit(self.code);}}
fn keep<F:Fn^(i32)->i32>(f:F)->F{return f;}
fn outer<F:Fn~(i32)->i32>(f:F)->F{
    var current=keep(f);
    current(1);
    return current;
}
fn main()->i32{
    let mark=Mark{code:77};
    var count=0;
    var handler=move(delta:i32)->i32=>{
        let label=mark.code;
        count+=delta;
        emit(48+count);
        return count;
    };
    var current=outer(handler);
    let second=current(1);
    let third=current(1);
    return second+third-5;
}
