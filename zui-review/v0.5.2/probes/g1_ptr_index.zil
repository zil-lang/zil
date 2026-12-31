struct @Ui { n: i32 }
fn main() -> i32 {
    let u: Ui@ = Ui { n: 3 }@;
    var handlers: Vec<Ui@u> = Vec.new();
    handlers.push(u);
    if handlers.len() == 1 && handlers[0].*.n == 3 { return 0; }
    return 1;
}
