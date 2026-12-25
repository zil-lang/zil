struct Event{payload:Vec<u8>,tag:i32,}
fn main()->i32{let b=Vec.new();let e=Event{payload:b,tag:1};let view=e.payload.as_slice();let h=(e:Event)->Event=>{return e;};let other=Event{payload:Vec.new(),tag:2};let a=h(other);let n=i32(view[0]);return n+a.tag;}
