pub struct State<T,F> {
    bytes: Vec<u8>,
    callback: F,
    value: T,
}

pub fn pack<T: Copy, F: Fn~(T~) -> i32>(callback: F, value: T) -> State<T,F> {
    return State::<T,F> { bytes: Vec.new(), callback: callback, value: value };
}

pub fn drive<T: Copy, G: Fn~(T~) -> i32>(state: State<T,G>, count: i32) -> i32 {
    var current = state;
    var index = 0;
    while index < count {
        if !current.bytes.reserve(i64(index + 1)) { return 1; }
        if !current.bytes.push(0u8) { return 1; }
        let callback = current.callback~;
        let value = current.value~;
        let result = callback(value);
        if result != 0 { return result; }
        index += 1;
    }
    return 0;
}
