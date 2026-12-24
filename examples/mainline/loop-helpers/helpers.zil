pub fn append<F: Fn~(i32~) -> i32>(callback: F~, value: i32~) -> i32 {
    return callback(value);
}

pub fn repeat<F: Fn~(i32~) -> i32>(callback: F~, value: i32~, observed: Vec<u8>, count: i64) -> i32 {
    var index: i64 = 0;
    while index < count {
        let length = append(callback, value);
        if length < 0 { return 1; }
        index += 1;
        if i64(length) != index + 1 { return 7; }
        if !observed.reserve(index) { return 1; }
        if !observed.push(u8(value.* - 1)) { return 2; }
        let view = observed.as_slice();
        emit(i32(view[index - 1]));
    }
    return 0;
}

extern "C" fn putchar(value: i32) -> i32;
pub fn emit(value: i32) { unsafe { putchar(value); } }
