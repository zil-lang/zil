struct El { id: i64 }
struct Metrics { n: i64 }
struct UiCore<@s> { m: Metrics@s }
impl<@s> UiCore<@s> {
    fn attach_one(self: UiCore<@s>@s, child: El) {
        self.*.m.*.n += child.id;
    }
    fn col<#N: usize>(self: UiCore<@s>@s, kids: [El; N]) -> El {
        var i: i64 = 0;
        while i < i64(N) {
            self.attach_one(kids[i]);
            i += 1;
        }
        return El { id: self.*.m.*.n };
    }
}
fn main() -> i32 {
    outer: {
        let m = Metrics { n: 0 }@outer;
        let c: UiCore<@outer>@outer = UiCore { m: m }@outer;
        let r = c.col([ El { id: 1 }, El { id: 2 } ]);
        if r.id == 3 { return 0; }
    }
    return 1;
}
