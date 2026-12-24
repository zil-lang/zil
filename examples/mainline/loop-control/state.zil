import helpers;

pub struct State<F> { observed: Vec<u8>, callback: F, }

pub fn make<F: Fn~(i32~) -> i32>(callback: F) -> State<F> {
    return State::<F> { observed: Vec.new(), callback: callback };
}

pub fn run<F: Fn~(i32~) -> i32>(state: State<F>, count: i64) -> i32 {
    var current = state;
    var value = 65;
    return helpers.repeat(current.callback~, value~, current.observed, count);
}
