struct R{n:i32,}struct Event{bytes:Vec<u8>,n:i32,}struct Reply{bytes:Vec<u8>,n:i32,}
fn keep<F:Fn(Event)->Reply>(f:F)->F{return f;}
fn main()->i32{let mark=R{n:1};let handler=move(event:Event)->Reply=>{let held=mark;return Reply{bytes:event.bytes,n:event.n+1};};let current=keep(handler);let reply=current(Event{bytes:Vec.new(),n:1});return reply.n-2;}
