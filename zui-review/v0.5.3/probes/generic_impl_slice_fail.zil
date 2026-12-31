struct El { id: i64 }
struct Metrics { n: i64 }
struct UiCore<@s> { m: Metrics@s }
impl<@s> UiCore<@s> {
    fn attach_slice(self: UiCore<@s>@s, kids: [El]^) -> El {
        self.*.m.*.n += kids.len();
        return El { id: self.*.m.*.n };
    }
    fn col<#N: usize>(self: UiCore<@s>@s, kids: [El; N]) -> El {
        return self.attach_slice(kids[..]);
    }
}
fn main() -> i32 {
    outer: {
        let m = Metrics { n: 0 }@outer;
        let c: UiCore<@outer>@outer = UiCore { m: m }@outer;
        let r = c.col([ El { id: 1 }, El { id: 2 } ]);
        if r.id == 2 { return 0; }
    }
    return 1;
}
