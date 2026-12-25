import model;
import collection;

pub struct State<F: ?Linear> {
    ticket: model.Ticket,
    children: Vec<model.Item>,
    pub callback: F,
    pub hits: i32,
    pub sum: i32,
    pub ready: bool,
}

struct Batch {
    items: Vec<model.Item>,
    ready: bool,
    sum: i32,
}

fn prepare(count: i32, start: i32) -> Batch {
    var items = collection.empty();
    let ready = collection.fill(items~, count, start);
    let total = collection.sum(items^);
    return Batch { items: items, ready: ready, sum: total };
}

pub fn create<F: ?Linear + Fn~() -> i32>(callback: F, count: i32) -> State<F> {
    let prepared = prepare(count, 68);
    return State::<F> { ticket: model.Ticket { code: 90 }, children: prepared.items, callback: callback, hits: 0, sum: prepared.sum, ready: prepared.ready };
}

pub fn tick<G: ?Linear + Fn~() -> i32>(state: State<G>) -> State<G> {
    var next = state;
    let callback = next.callback~;
    next.hits = callback();
    return next;
}

pub fn replace_children<F: ?Linear + Fn~() -> i32>(state: State<F>, count: i32) -> State<F> {
    var next = state;
    let replacement = prepare(count, 77);
    if !replacement.ready {
        next.ready = false;
        next.sum = collection.sum(next.children^);
        return next;
    }
    next.children = replacement.items;
    next.sum = collection.sum(next.children^);
    next.ready = true;
    return next;
}

pub fn grow<F: ?Linear + Fn~() -> i32>(state: State<F>, capacity: i64) -> State<F> {
    var next = state;
    next.ready = collection.grow(next.children~, capacity);
    next.sum = collection.sum(next.children^);
    return next;
}

pub fn take_then_exit<F: ?Linear + Fn~() -> i32>(state: State<F>) -> i32 {
    var current = state;
    var callback = current.callback;
    let children = current.children;
    if collection.sum(children^) != current.sum { return 2; }
    if callback() != 1 || callback() != 2 { return 3; }
    return 1;
}
