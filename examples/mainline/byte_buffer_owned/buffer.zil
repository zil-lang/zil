// Growth policy is ordinary ZIL code; the primitive push never allocates.
pub fn create() -> Vec<u8> {
    return Vec.new();
}

pub fn relay(value: Vec<u8>) -> Vec<u8> {
    return value;
}

pub fn append(value: Vec<u8>~, byte: u8) -> bool {
    let length = value.len();
    let capacity = value.capacity();
    if length == capacity {
        var next: i64 = 8;
        if capacity > 0 {
            if capacity > 4611686018427387903 { return false; }
            next = capacity * 2;
        }
        if !value.reserve(next) { return false; }
    }
    value.try_push(byte) match {
        .ok(_) => { return true; },
        .err(_) => { return false; }
    };
}

pub fn view(value: Vec<u8>^) -> [u8]^ {
    return value.as_slice();
}

pub fn view_mut(value: Vec<u8>~) -> [u8]~ {
    return value.as_mut_slice();
}
