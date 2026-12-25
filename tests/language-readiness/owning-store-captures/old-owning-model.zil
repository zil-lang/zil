struct R{n:i32,} struct Item{r:R,} struct Model{values:Vec<Item>,} fn make()->Model{let s:Vec<Item>=Vec.new();s.reserve(1);s.push(Item{r:R{n:42}});return Model{values:s};} fn relay(m:Model)->Model=>m;
fn main()->i32{let m=relay(make());return i32(m.values.len());}
