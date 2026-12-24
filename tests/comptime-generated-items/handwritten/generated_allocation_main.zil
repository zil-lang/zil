import allocation as generated;
fn main()->i32!() {
    let item=generated.make_generated(false)!;
    return generated.check_generated(item);
}
