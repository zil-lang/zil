extern "C" fn putchar(value:i32)->i32;

pub struct Mark{code:i32,}
impl Drop for Mark{fn drop(self~) {trust{putchar(self.code);}}}

pub fn mark(code:i32)->Mark{
    return Mark{code:code};
}
pub fn emit(value:i32){trust{putchar(value);}}
