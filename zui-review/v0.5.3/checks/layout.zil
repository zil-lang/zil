import std.meta as meta;
#[repr(C)]
struct Pos { x: i32, y: i32 }
fn main() -> i32 {
    let y = #(meta.layout(Pos).field_offsets[1]);
    if y == 4 { 0 } else { 1 }
}
