struct View<@a>{p:i64^a,bytes:Vec<u8>,}fn make<@a>(p:i64^a)->View<@a>{let b=Vec.new();return View::<@a>{p:p,bytes:b};}fn main()->i32{let n:i64=42;let v=make(n^);return i32(v.p.*);}
