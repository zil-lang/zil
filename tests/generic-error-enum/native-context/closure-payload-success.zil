enum Fault { Bad, }
struct Token { code:i32, }
impl Drop for Token { fn drop(self~) { unsafe { putchar(self.code); } } }
extern "C" fn putchar(code:i32)->i32;
fn next(p:i32~)->i32 { p.*+=1;return 7; }
fn main()->i32!Fault {
    let token=Token{code:65};
    var calls=0;
    var f=(value:i32!Fault, later:i32)->i32!Fault=>{
        calls+=1;
        return value!+later+token.code-65;
    };
    var count=0;
    let value=f(next(count~),count)!;
    return value+count+calls-10;
}
