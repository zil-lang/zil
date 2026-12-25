struct Event{payload:Vec<u8>,tag:i32,}struct Reply{payload:Vec<u8>,tag:i32,}
fn dispatch<F:Fn(Event)->Reply>(f:F,event:Event)->Reply{return f(event);}
fn main()->i32{let bytes=Vec.new();if !bytes.reserve(3){return 1;}let handler=(event:Event)->Reply=>{return Reply{payload:event.payload,tag:event.tag+1};};let reply=dispatch(handler,Event{payload:bytes,tag:65});return reply.tag-66;}
