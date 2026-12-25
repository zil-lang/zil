import model;
import callbacks;
import collection;

extern "C" fn getchar() -> i32;
fn input() -> i32 { unsafe { return getchar() - 48; } }

struct Batch { items: Vec<model.Item>, bytes: Vec<u8>, }
struct State<F> {
    items: Vec<model.Item>,
    callback: F,
    hits: i32,
    bytes: Vec<u8>,
}
fn batch() -> Batch => Batch { items: collection.empty(), bytes: Vec.new() };
fn pack<F: Fn~() -> i32>(callback: F) -> State<F> {
    let prepared = batch();
    return State::<F> { items: prepared.items, callback: callback, hits: 0, bytes: prepared.bytes };
}

fn main() -> i32 {
    let count = input();
    if count < 1 || count > 2 { return 9; }
    var current = pack(callbacks.make(65));
    let callback = current.callback~;
    if !collection.reserve(current.items, i64(count)) { return callback() + 20; }
    var i = 0;
    while i < count {
        collection.append(current.items, 66 + i);
        i += 1;
    }
    let selected = current.items.at(i64(count - 1));
    current.hits = selected.code;
    current.hits += callback();
    current.hits += callback();
    if !current.bytes.reserve(4) { return callback() + 19; }
    current.bytes.push(9u8);
    let bytes = current.bytes.as_slice();
    let child = current.items.at(i64(count - 1));
    current.hits += callback();
    let total = current.hits + child.code + i32(bytes.len());
    return total - (2 * (65 + count) + 7);
}
