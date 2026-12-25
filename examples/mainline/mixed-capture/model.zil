extern "C" fn putchar(x:i32)->i32;

pub struct Counter{code:i32,pub n:i32,}
impl Drop for Counter{fn drop(self~) {unsafe{putchar(self.code);}}}

pub fn make(code:i32,n:i32)->Counter{
    return Counter{code:code,n:n};
}

pub fn emit(n:i32){unsafe{putchar(n);}}
