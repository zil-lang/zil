pub fn peek<F: Fn^() -> [u8]^>(callback: F^) -> [u8]^ {
    return callback();
}

pub fn append<F: Fn~(u8) -> [u8]^>(callback: F~, value: u8) -> [u8]^ {
    return callback(value);
}
extern "C" fn putchar(value: i32) -> i32;
pub fn emit(value: i32) { unsafe { putchar(value); } }

