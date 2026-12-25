extern "C" fn putchar(n: i32) -> i32;
struct Ticket { code: i32, }
impl Drop for Ticket { fn drop(self~) { unsafe { putchar(self.code); } } }
struct Item { ticket: Ticket, value: i32, }
struct Catalog { rows: Vec<Item>, }

fn make(value: i32^) -> #Fn^() -> i32 { return move () => value.*; }
fn grow(rows: Vec<Item>~) -> bool { return rows.reserve(2); }
fn peek<@a>(catalog: Catalog^a) -> Option<Item^a> {
    if catalog.rows.len() == 0 { return Option.None(); }
    return Option.Some(catalog.rows.at(0));
}

fn main() -> i32 {
    let expected = 42;
    let read = make(expected^);
    var rows: Vec<Item> = Vec.new();
    if !grow(rows~) { return 1; }
    rows.push(Item { ticket: Ticket { code: 65 }, value: 42 });
    let catalog = Catalog { rows: rows };
    let saved = peek(catalog^);
    saved match {
        Option.Some(item) => { return item.value - read(); }
        Option.None() => { return 2; }
    };
}
