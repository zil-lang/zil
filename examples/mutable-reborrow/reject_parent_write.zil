fn answer() -> i32 {
    var value = 1;
    let parent = value~;
    let child = parent.*~;
    parent.* = 2;
    return child.*;
}
