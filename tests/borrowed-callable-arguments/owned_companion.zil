struct Leaf{bytes:Vec<u8>,}
struct Items{store:Vec<Leaf>,}
struct Fault{items:Items,}
fn keep<F:Fn(i32)->i32>(f:F,data:Items!Fault)->F{return f;}
fn main(){let store:Vec<Leaf>=Vec.new();let data:Items!Fault=Items{store:store};let current=keep((n:i32)=>n,data);}
