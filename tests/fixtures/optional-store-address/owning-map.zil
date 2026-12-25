import std.owning_map;
import std.owning_entries;

struct Key { data: Vec<u8>, id: i64, }
impl owning_map.KeyEq for Key { fn same(self: Self^, other: Self^) -> bool { return self.id == other.id; } }
struct Value { data: Vec<u8>, number: i64, }

fn inspect<@s>(found: Option<Value^s>) -> i64 {
    found match {
        Option.Some(value) => { return value.number; }
        Option.None() => { return -1; }
    };
}

fn result() -> i64 {
    var map = owning_map.new::<Key, Value>();
    let key = Key { data: Vec.new(), id: 7 };
    let value = Value { data: Vec.new(), number: 42 };
    owning_map.insert_or_replace::<Key, Value>(map~, owning_entries.Entry::<Key, Value> { key: key, value: value }) match {
        .ok(_) => {}
        .err(_) => { return 1; }
    };
    let query = Key { data: Vec.new(), id: 7 };
    let found = owning_map.get::<Key, Value>(map^, query^);
    let observed = inspect(found);
    return observed;
}

fn main() -> i32 { return i32(result() - 42); }
