enum Fault { Bad }
resource Token { code:i32 }
impl Drop for Token { fn drop(self:Self) { unsafe { putchar(.code); } } }
extern "C" fn putchar(code:i32)->i32;
fn dispose(give token:Token) {}
fn fail()->i32!Fault { unsafe { putchar(66); } return Fault.Bad; }
fn main()->i32!Fault {
    let token=Token{code:65};
    let f=move(value:i32!Fault,later:i32)->i32!Fault=>{
        unsafe { putchar(88); }
        dispose(give token);
        return value!+later;
    };
    return f(7,fail()!);
}
