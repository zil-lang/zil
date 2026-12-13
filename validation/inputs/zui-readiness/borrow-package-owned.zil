package View<@a>{p:i64^a;manages bytes:ByteBuffer}fn make<@a>(p:i64^a)->View<@a>{let b=bytes_new();return View::<@a>{p:p,bytes:give b}}fn main()->i32{let n:i64=42;let v=make(n^);return i32(v.p.*)}
