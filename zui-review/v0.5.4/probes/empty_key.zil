struct Host { entries: Pool<i32>, saved: Option<Key<@self.entries>> }
fn main() -> i32 {
    var h = Host { entries: Pool.new(), saved: Option.None() };
    if h.entries.len() == 0 { return 0; }
    return 1;
}
