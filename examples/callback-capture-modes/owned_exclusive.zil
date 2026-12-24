extern "C" fn putchar(code:i32)->i32;
struct Token { code:i32, }
impl Drop for Token { fn drop(self~) { unsafe { putchar(self.code); } } }
fn main()->i32 {
    var token=Token{code:65};
    var next=move ()=>{token.code+=1;token.code};
    if next()!=66 || next()!=67 {return 1;}
    return 0;
}
