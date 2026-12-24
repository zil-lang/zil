pub struct Tag { pub sequence: i64, pub valid: bool, }
pub struct Guard { pub code: i32, }
impl Drop for Guard { fn drop(self~) { emit(self.code); } }

extern "C" fn putchar(value: i32) -> i32;
extern "C" fn getchar() -> i32;

pub fn emit(value: i32) { unsafe { putchar(value); } }
pub fn read() -> i32 { unsafe { return getchar(); } }

pub fn fail_label() -> i32!() { emit(69); return .err(()); }
pub fn fail_flag() -> bool!() { emit(69); return .err(()); }
