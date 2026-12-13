import helpers

pub package State<F> { manages observed: ByteBuffer; callback: F }

pub fn make<F: FnMut(i32~) -> i32>(callback: F) -> State<F> {
    return State::<F> { observed: bytes_new(), callback: callback }
}

pub fn run<F: FnMut(i32~) -> i32 + SyncDrop>(state: State<F>, first: i32, count: i64) -> i32 {
    var current = state
    var value = first
    return helpers.repeat(current.callback~, value~, current.observed, count)
}
