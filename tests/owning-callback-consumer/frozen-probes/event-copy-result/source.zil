struct Event{payload:Vec<u8>,tag:i32,}
fn main()->i32{let bytes=Vec.new();if !bytes.reserve(3){return 1;}let handler=(event:Event)->i32=>{return event.tag;};let result=handler(Event{payload:bytes,tag:7});return result-7;}
