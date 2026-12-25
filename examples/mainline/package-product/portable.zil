// 206 consumer draft: not yet a language execution or accepted fixture.
pub struct Marker { pub code: i32, }
impl Drop for Marker { fn drop(self~) { emit(self.code); } }
extern "C" fn putchar(value: i32) -> i32;
extern "C" fn getchar() -> i32;
pub fn emit(value: i32) { unsafe { putchar(value); } }
pub fn read() -> i32 { unsafe { return getchar(); } }
pub fn fail_tag() -> i32!() { emit(69); return .err(()); }
