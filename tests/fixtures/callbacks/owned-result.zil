struct Reply{payload:Vec<u8>,tag:i32,}
fn main()->i32{let bytes=Vec.new();if !bytes.reserve(3){return 1;}let handler=move()->Reply=>{return Reply{payload:bytes,tag:7};};let reply=handler();return reply.tag-7;}
