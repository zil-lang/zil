import model;
import panel;

fn main() -> i32!model.Fault {
    let state = panel.prepare()!;
    let children = state.children;
    return .err(model.Fault.Prepare);
}
