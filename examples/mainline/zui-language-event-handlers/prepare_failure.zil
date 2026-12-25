import model;
import panel;

fn main() -> i32!model.Fault {
    var state = panel.prepare()!;
    state.children = [model.prepare(67, false)!, model.prepare(68, true)!];
    return 0;
}
