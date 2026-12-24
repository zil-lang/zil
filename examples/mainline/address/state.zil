import helpers;

pub struct State<F> { observed: Vec<u8>, callback: F, next: i32, count: i64, }

pub fn make<F: Fn~(i32~) -> i32>(callback: F, next: i32) -> State<F> {
    return State::<F> { observed: Vec.new(), callback: callback, next: next, count: 0 };
}

pub fn run<F: Fn~(i32~) -> i32>(state: State<F>, count: i64) -> i32 {
    var current = state;
    while current.count < count {
        let callback = current.callback~;
        var next = current.next;
        let length = callback(next~);
        if length < 0 { return 1; }
        current.next = next;
        current.count += 1;
        if i64(length) != current.count + 1 { return 7; }
        if !current.observed.reserve(current.count) { return 1; }
        if !current.observed.push(u8(current.next - 1)) { return 2; }
        let view = current.observed.as_slice();
        helpers.emit(i32(view[current.count - 1]));
    }
    return 0;
}
