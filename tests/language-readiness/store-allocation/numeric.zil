extern "C" fn putchar(value: i32) -> i32;
struct Inner { unit: (), flag: bool, tiny: u8, short: u16, negative: i32, }
struct Sample { inner: Inner, pair: (u64, usize), lanes: [i64; 2], single: f32, double: f64, tag: i32, }

fn sample(tag: i32) -> Sample {
    return Sample {
        inner: Inner { unit: (), flag: true, tiny: 251u8, short: 65001u16, negative: -1234567 },
        pair: (18446744073709551615u64, 4294967295usize),
        lanes: [-9223372036854775807, 9223372036854775807],
        single: 1.25f32,
        double: -9.5f64,
        tag: tag,
    };
}

fn intact(value: Sample, tag: i32) -> bool {
    return value.inner.flag &&
        value.inner.tiny == 251u8 &&
        value.inner.short == 65001u16 &&
        value.inner.negative == -1234567 &&
        value.pair.0 == 18446744073709551615u64 &&
        value.pair.1 == 4294967295usize &&
        value.lanes[0] == -9223372036854775807 &&
        value.lanes[1] == 9223372036854775807 &&
        value.single == 1.25f32 &&
        value.double == -9.5f64 &&
        value.tag == tag;
}

fn copy<T: Copy>(value: T) -> T { return value; }
fn pop(items: Vec<Sample>~) -> Option<Sample> { return items.pop(); }

fn main() -> i32 {
    var items: Vec<Sample> = Vec.new();
    if items.len() != 0 || items.capacity() != 0 { return 1; }
    items.pop() match { Option.Some(_) => { return 2; }, Option.None() => {} };
    if !items.reserve(2) { return 3; }
    var first = sample(41);
    let first_copy = copy(first);
    items.push(first_copy);
    first.inner.tiny = 1u8;
    first.tag = 99;
    items.push(sample(42));
    if items.len() != 2 || items.capacity() != 2 { return 10; }
    if items.reserve(-1) || items.reserve(9223372036854775807) { return 11; }
    if items.len() != 2 || items.capacity() != 2 { return 12; }
    if !intact(items.at(0).*, 41) || !intact(items.at(1).*, 42) { return 13; }
    let popped = pop(items~);
    let popped_copy = copy(popped);
    popped match { Option.Some(value) => { if !intact(value, 42) { return 14; } }, Option.None() => { return 15; } };
    popped_copy match { Option.Some(value) => { if !intact(value, 42) { return 16; } }, Option.None() => { return 17; } };
    items.pop() match { Option.Some(value) => { if !intact(value, 41) { return 18; } }, Option.None() => { return 19; } };
    items.pop() match { Option.Some(_) => { return 20; }, Option.None() => {} };
    if items.len() != 0 || items.capacity() != 2 { return 21; }
    unsafe { putchar(80); putchar(79); putchar(68); putchar(10); }
    return 0;
}
