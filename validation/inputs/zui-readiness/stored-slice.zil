struct View<@a>{p:[i64]^a,}fn make<@a>(p:[i64]^a)->View<@a>{return View::<@a>{p:p};}fn main()->i32{let n:[i64;2]=[20,22];let v=make(n[..]^);return i32(v.p[0]+v.p[1]);}
