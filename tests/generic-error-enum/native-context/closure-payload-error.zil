enum Fault { Bad, }
struct Token { code:i32, }
impl Drop for Token { fn drop(self~) { trust { putchar(self.code); } } }
extern "C" fn putchar(code:i32)->i32;
fn dispose(token:Token) {}
fn bad()->Fault { trust { putchar(66); } return Fault.Bad; }
fn main()->i32!Fault {
    let token=Token{code:65};
    let f=move(value:i32!Fault)->i32!Fault=>{
        dispose(token);
        return value;
    };
    return f(.err(bad()));
}
