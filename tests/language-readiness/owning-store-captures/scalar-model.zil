struct Model{values:Vec<i32>,} fn make()->Model{let s:Vec<i32>=Vec.new();s.reserve(1);s.push(42);return Model{values:s};} fn relay(m:Model)->Model=>m;
fn main()->i32{let m=relay(make());return i32(m.values.len());}
