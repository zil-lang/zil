extern "C" fn putchar(value: i32) -> i32;
pub fn emit(value: i32) { unsafe { putchar(value); } }

struct Iteration { code: i32, }
impl Drop for Iteration { fn drop(self~) { emit(self.code); } }

pub fn append<F: Fn~(i32~) -> i32>(callback: F~, value: i32~) -> i32 {
    return callback(value);
}

pub fn repeat<F: Fn~(i32~) -> i32>(callback: F~, value: i32~, observed: Vec<u8>, count: i64) -> i32 {
    var complete: i64 = 0;
    for index in 0..count {
        let guard = Iteration { code: 48 + i32(index) };
        let scratch = Vec.new();
        if !scratch.reserve(1) { return 1; }
        if !scratch.push(u8(index)) { return 2; }
        let view = scratch.as_slice();
        if i64(view[0]) != index { return 8; }
        if index == 1 { continue; }
        if index == 4 { break; }
        let length = append(callback, value);
        if length < 0 { return 1; }
        if i64(length) != complete + 1 { return 7; }
        if !observed.reserve(complete + 1) { return 1; }
        if !observed.push(u8(value.* - 1)) { return 2; }
        emit(value.* - 1);
        complete += 1;
    }
    return 0;
}
