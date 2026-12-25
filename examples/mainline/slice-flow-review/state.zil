import helpers;
pub struct State<F> { observed: Vec<u8>, callback: F, counter: i32, }
pub fn make<F: Fn~([u8]~, i32~) -> i32>(callback: F) -> State<F> {
    return State::<F> { observed: Vec.new(), callback: callback, counter: 65 };
}
pub fn run<F: Fn~([u8]~, i32~) -> i32>(state: State<F>, count: i64) -> i32 {
    var current = state;
    if !current.observed.reserve(1) { return 1; }
    if !current.observed.push(0u8) { return 2; }
    let window = current.observed.as_mut_slice();
    let empty = helpers.repeat(current.callback~, window, current.counter~, 0);
    if empty != 0 { return 6; }
    return helpers.repeat(current.callback~, window, current.counter~, count);
}
