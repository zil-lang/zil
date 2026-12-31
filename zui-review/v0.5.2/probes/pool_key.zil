struct State { value: i32 }
fn main() -> i32 {
    var pool: Pool<State> = Pool.new();
    let first = pool.put(State { value: 7 });
    pool.remove(first) match {
        Some(row) => { if row.value != 7 { return 1; } },
        None => { return 2; }
    };
    let next = pool.put(State { value: 9 });
    pool.get(first) match {
        Some(_) => { return 3; },
        None => {}
    };
    pool.get(next) match {
        Some(row) => { if row.value != 9 { return 4; } },
        None => { return 5; }
    };
    0
}
