struct @Ui { owner: i64 }
struct El<@r> { ui: Ui@r, id: i64 }
fn same_owner<@r>(u: Ui@r, el: El<@r>) -> bool {
    u.*.owner == el.ui.*.owner
}
fn distinct<@r>(a: El<@r>, b: El<@r>) -> bool {
    a.id != b.id || a.ui.*.owner != b.ui.*.owner
}
fn main() -> i32 {
    root: {
        let a: Ui@root = Ui { owner: 1 }@root;
        let b: Ui@root = Ui { owner: 2 }@root;
        let el = El { ui: a, id: 1 };
        if !same_owner(a, el) { return 1; }
        if same_owner(b, el) { return 2; }
        if distinct(el, el) { return 3; }
    }
    0
}
