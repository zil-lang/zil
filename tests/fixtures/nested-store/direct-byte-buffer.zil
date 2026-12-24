fn main() -> i32 {
    var outer: Vec<Vec<u8>> = Vec.new();
    if !outer.reserve(1) { return 1; }
    var bytes: Vec<u8> = Vec.new();
    if !bytes.reserve(2) { return 2; }
    bytes.push(65u8);
    bytes.push(66u8);
    outer.push(bytes);
    if !outer.reserve(2) { return 3; }
    outer.pop() match {
        Option.Some(moved) => {
            let view = moved.as_slice();
            return i32(view[0]) + i32(view[1]) - 131;
        }
        Option.None() => { return 4; }
    };
}
