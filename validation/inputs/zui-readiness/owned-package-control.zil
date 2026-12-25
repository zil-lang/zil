struct View{p:i64,bytes:Vec<u8>,}fn make(p:i64)->View{let b=Vec.new();return View{p:p,bytes:b};}fn main()->i32{let v=make(42);return i32(v.p);}
