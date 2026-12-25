extern "C" fn putchar(code:i32)->i32;
struct Token { code:i32, }
impl Drop for Token { fn drop(self~) { unsafe { putchar(self.code); } } }
fn main()->i32 {
    var token=Token{code:65};
    if token.code!=65 {return 1;}
    token.code=66;
    let read=()=>token.code;
    if read()!=66 {return 2;}
    var write=()=>{token.code=67;};
    write();
    if token.code!=67 {return 3;}
    return 0;
}
