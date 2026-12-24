import model;
import factory;
import io;

struct Token { code: i32, }
impl Drop for Token {
    fn drop(self~) { io.emit(self.code); }
}
struct Buffers { b: Vec<u8>, c: Vec<u8>, }

fn value() -> i64 {
    let token = Token { code: 84 };
    var p = Buffers { b: Vec.new(), c: Vec.new() };
    if !p.b.reserve(4) { return -1; }
    if !p.b.push(2u8) { return -1; }
    let view = p.b.as_slice();
    let old = p.c;
    p.c = Vec.new();
    if !p.c.reserve(16) { return -2; }
    if !p.c.push(40u8) { return -3; }
    let seed = #(model.pack(10));
    var first = factory.make(model.unpack(seed));
    var second = factory.make(20);
    let a = first(model.pack(2));
    let b = second(model.pack(3));
    return a + b + first(model.pack(1)) + i64(view[0]) + old.len();
}
