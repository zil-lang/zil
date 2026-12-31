struct @Ui { n: i64 }
fn build<@r>(f: #Fn^() -> Ui@r) -> Ui@r { f() }
fn view<@r>(u: Ui@r) -> Ui@r { build.<@r>(() => u) }
fn main() -> i32 {
    let u: Ui@ = Ui { n: 12 }@;
    if view(u).*.n == 12 { 0 } else { 1 }
}
