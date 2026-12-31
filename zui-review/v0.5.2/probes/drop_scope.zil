struct Count { n: i32 }
struct Handler<@s> { drops: Count@s }
impl<@s> Drop for Handler<@s> {
    fn drop(self~) { self.drops.n += 1; }
}
fn main() -> i32 {
    outer: {
        let count = Count { n: 0 }@outer;
        ui: {
            for i in 0..1000 {
                let h = Handler { drops: count }@ui;
                if h.drops.n != 0 { return 1; }
            }
            if count.n != 0 { return 2; }
        }
        if count.n != 1000 { return 3; }
    }
    0
}
