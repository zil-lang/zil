import std.owning_map;
import std.owning_entries;
extern "C" fn putchar(value: i32) -> i32;

struct Ticket { code: i32, }
impl Drop for Ticket { fn drop(self~) { unsafe { putchar(self.code); } } }

struct Key { ticket: Ticket, id: i64, }
impl owning_map.KeyEq for Key { fn same(self: Self^, other: Self^) -> bool { return self.id == other.id; } }

struct Value { ticket: Ticket, number: i64, }

fn inspect<@s>(found: Option<Value^s>) -> i64 {
    found match {
        Option.Some(value) => { return value.number; }
        Option.None() => { return -1; }
    };
}

fn result() -> i64 {
    var map = owning_map.new::<Key, Value>();
    let key = Key { ticket: Ticket { code: 65 }, id: 7 };
    let value = Value { ticket: Ticket { code: 66 }, number: 42 };
    owning_map.insert_or_replace::<Key, Value>(map~, owning_entries.Entry::<Key, Value> { key: key, value: value }) match {
        .ok(_) => {}
        .err(_) => { return 1; }
    };
    let query = Key { ticket: Ticket { code: 67 }, id: 7 };
    let found = owning_map.get::<Key, Value>(map^, query^);
    let observed = inspect(found);
    return observed;
}

fn main() -> i32 { return i32(result() - 42); }
