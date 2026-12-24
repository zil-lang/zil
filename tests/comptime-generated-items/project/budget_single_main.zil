import generators as gen;
fn main()->i32 {
    let first:#(gen.type_id(i32))=1;
    return first-1;
}
