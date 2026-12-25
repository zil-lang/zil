extern "C" fn getchar() -> i32;
extern "C" fn putchar(value: i32) -> i32;

pub fn read() -> i32 {
    trust { return getchar(); }
}

pub fn emit(value: i32) {
    trust { putchar(value); }
}
