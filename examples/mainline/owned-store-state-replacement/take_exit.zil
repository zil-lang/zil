import state

fn main() -> i32!void {
    return state.take_then_error(state.make()!)
}
