struct Count { n: i32 }
struct Handler<@s> { drops: Count@s }
impl<@s> Drop for Handler<@s> {
    fn drop(self~) { self.drops.n += 1; }
}
fn main() -> i32 {
    outer: {
        let count = Count { n: 0 }@outer;
        var pool: Pool<Handler<@outer>> = Pool.new();
        for i in 0..1000 {
            let key = pool.put(Handler { drops: count });
            pool.remove(key) match {
                Some(_) => {},
                None => { return 2; }
            };
            if count.n != i32(i) + 1 { return 3; }
        }
        if count.n != 1000 { return 4; }
    }
    0
}
