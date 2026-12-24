enum Fault { Bad, }
struct Token { code:i32, }
impl Drop for Token { fn drop(self~) { trust { putchar(self.code); } } }
extern "C" fn putchar(code:i32)->i32;
fn dispose(token:Token) {}
fn fail()->i32!Fault { trust { putchar(66); } return .err(Fault.Bad); }
fn main()->i32!Fault {
    let token=Token{code:65};
    let f=move(value:i32!Fault,later:i32)->i32!Fault=>{
        trust { putchar(88); }
        dispose(token);
        return value!+later;
    };
    return f(7,fail()!);
}
