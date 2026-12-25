extern "C" fn putchar(n: i32) -> i32;
struct Ticket { code: i32, }
impl Drop for Ticket { fn drop(self~) { unsafe { putchar(self.code); } } }
struct Item { ticket: Ticket, value: i32, }
struct Row { inner: Vec<Item>, mark: Ticket, }
struct Catalog { rows: Vec<Row>, }

fn peek<@a>(catalog: Catalog^a, index: i64) -> Option<Item^a> {
    if index < 0 || index >= catalog.rows.len() { return Option.None(); }
    let row = catalog.rows.at(index);
    if row.inner.len() == 0 { return Option.None(); }
    let item = row.inner.at(0);
    return Option.Some(item);
}

fn forward<@a>(catalog: Catalog^a, index: i64) -> Option<Item^a> { return peek(catalog, index); }

fn main() -> i32 {
    var inner: Vec<Item> = Vec.new();
    if !inner.reserve(1) { return 1; }
    inner.push(Item { ticket: Ticket { code: 65 }, value: 42 });
    var rows: Vec<Row> = Vec.new();
    if !rows.reserve(1) { return 2; }
    rows.push(Row { inner: inner, mark: Ticket { code: 82 } });
    let catalog = Catalog { rows: rows };
    let saved = forward(catalog^, 0);
    saved match {
        Option.Some(item) => { return item.value - 42; }
        Option.None() => { return 3; }
    };
}
