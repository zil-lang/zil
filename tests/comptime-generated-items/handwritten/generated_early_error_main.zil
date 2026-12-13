import allocation as generated
fn main()->i32!void {
    let item=generated.make_generated(true)!;
    return generated.check_generated(item)
}
