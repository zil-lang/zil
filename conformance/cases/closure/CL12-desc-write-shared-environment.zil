struct Node {
    value: i64,
}
fn twice<F: Fn^() -> ()>(callback: F) {
    callback();
    callback();
}
fn check<@p>(node: Node@p) -> i64 with @p~ {
    let update = () => {
        node.value += 1;
    };
    twice(update);
    return node.value;
}
