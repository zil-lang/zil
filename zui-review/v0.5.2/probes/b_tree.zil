struct @Ui { next: i64, edges: i64, trace: i64 }
struct El<@r> { ui: Ui@r, id: i64 }
impl Ui {
    fn txt<@r>(self: Ui@r, value: i64) -> El<@r> {
        self.*.next += 1;
        self.*.trace = self.*.trace * 10 + value;
        El { ui: self, id: self.*.next }
    }
    fn col_slice<@r>(self: Ui@r, kids: [El<@r>]^) -> El<@r> {
        self.*.edges += kids.len();
        self.txt(9)
    }
    fn col<@r, #N: usize>(self: Ui@r, kids: [El<@r>; N]) -> El<@r> {
        self.col_slice(kids[..])
    }
    fn when<@r>(self: Ui@r, f: #Fn^(Ui@r) -> El<@r>) -> El<@r> { f(self) }
}
fn view<@r>(u: Ui@r, flag: bool) -> El<@r> {
    u.col([
        u.col([]),
        u.col([u.txt(1), if flag { u.txt(2) } else { u.txt(3) }]),
        u.when(u => u.txt(4)),
    ])
}
fn main() -> i32 {
    let u: Ui@ = Ui { next: 0, edges: 0, trace: 0 }@;
    let root = view(u, true);
    if root.id != 6 || u.*.edges != 5 { return 1; }
    if u.*.trace != 912949 { return 2; }
    0
}
