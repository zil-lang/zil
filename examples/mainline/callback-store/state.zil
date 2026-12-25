import portable;

struct Mark { code: i32, }
impl Drop for Mark { fn drop(self~) { portable.emit(self.code); } }

pub struct Pair<T,F> {
    marker: Mark,
    first: F,
    second: F,
    tag: T,
}

struct Item<T,F> {
    marker: Mark,
    callback: F,
    tag: T,
}

pub fn pack<T: Copy, F: Fn~([u8]~) -> i32>(
    first: F, second: F, tag: T
) -> Pair<T,F> {
    return Pair::<T,F> {
        marker: Mark { code: 90 }, first: first, second: second, tag: tag
    };
}

fn invoke<F: Fn~([u8]~) -> i32>(
    callback: F~, values: [u8]~, expected: i32
) -> i32 {
    let result = callback(values);
    if result < 0 { return 1; }
    if result != expected { return 8; }
    return 0;
}

pub fn drive<T: Copy, G: Fn~([u8]~) -> i32>(
    pair: Pair<T,G>, values: [u8]~, count: i32
) -> (i32, T)!() {
    let tag = pair.tag;
    let items: Vec<Item<T,G>> = Vec.new();
    if !items.reserve(2) { return (1, tag); }
    items.push(Item::<T, G> {
        marker: Mark { code: 49 }, callback: pair.first, tag: tag
    });
    items.push(Item::<T, G> {
        marker: Mark { code: 50 }, callback: pair.second, tag: tag
    });
    var at = 0;
    var completed = 0;
    while at < count {
        if at == 1 {
            at += 1;
            continue;
        }
        if at == 4 { break; }
        let a = items.at_mut(0);
        let first = invoke(a.callback~, values, completed * 2 + 1);
        if first != 0 { return (first, tag); }
        let b = items.at_mut(1);
        let second = invoke(b.callback~, values, completed * 2 + 1);
        if second != 0 { return (second, tag); }
        let reverse_b = items.at_mut(1);
        let third = invoke(reverse_b.callback~, values, completed * 2 + 2);
        if third != 0 { return (third, tag); }
        let reverse_a = items.at_mut(0);
        let fourth = invoke(reverse_a.callback~, values, completed * 2 + 2);
        if fourth != 0 { return (fourth, tag); }
        completed += 1;
        at += 1;
    }
    if !items.reserve(4) {
        if items.len() != 2 || items.capacity() != 2 { return (8, tag); }
        return (1, tag);
    }
    if items.len() != 2 || items.capacity() != 4 { return (8, tag); }
    var last = items.pop()!;
    if items.len() != 1 { return (8, tag); }
    if count > 0 {
        let final = invoke(last.callback~, values, completed * 2 + 1);
        if final != 0 { return (final, tag); }
    }
    return (0, last.tag);
}
