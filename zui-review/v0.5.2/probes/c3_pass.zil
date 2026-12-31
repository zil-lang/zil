struct @Ui { n: i64 }
struct El<@r> { ui: Ui@r, id: i64 }
impl Ui {
    fn txt<@r>(self: Ui@r) -> El<@r> { self.*.n += 1; return El { ui: self, id: self.*.n }; }
    fn when<@r>(self: Ui@r, f: #Fn^(Ui@r) -> El<@r>) -> El<@r> { return f(self); }
}
fn view<@r>(u: Ui@r) -> El<@r> { return u.when(u => u.txt()); }
fn main() -> i32 { let u: Ui@ = Ui { n: 0 }@; if view(u).id == 1 { return 0; } return 1; }
