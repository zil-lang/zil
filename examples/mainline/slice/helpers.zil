pub fn read<F: Fn^([u8]^) -> i32>(callback: F^, values: [u8]^) -> i32 {
    return callback(values);
}

pub fn edit<F: Fn~([u8]~) -> i32>(callback: F~, values: [u8]~) -> i32 {
    return callback(values);
}

pub fn consume<F: Fn^([u8]~) -> i32>(callback: F, values: [u8]~) -> i32 {
    return callback(values);
}

pub fn extra<F: Fn^() -> i32>(callback: F^, values: [u8]^) -> i32 {
    return callback() + i32(values[0]);
}

extern "C" fn putchar(value: i32) -> i32;
pub fn emit(value: i32) { trust { putchar(value); } }
