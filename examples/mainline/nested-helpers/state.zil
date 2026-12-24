import helpers;

pub struct State<F> { storage: Vec<u8>, callback: F, count: i64, }

pub fn make<F: Fn~(u8) -> [u8]^>(callback: F) -> State<F> {
    return State::<F> { storage: Vec.new(), callback: callback, count: 0 };
}

pub fn run<F: Fn~(u8) -> [u8]^>(state: State<F>, count: i64) -> i32 {
    var current = state;
    while current.count < count {
        let callback = current.callback~;
        let view = helpers.append(callback, u8(current.count + 66));
        current.count += 1;
        if view.len() != current.count { return 1; }
        helpers.emit(i32(view[current.count - 1]));
    }
    return 0;
}
