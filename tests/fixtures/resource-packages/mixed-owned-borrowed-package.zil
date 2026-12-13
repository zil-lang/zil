package Session<@a>{manages bytes:ByteBuffer;pointer:i32~a}
fn make<@a>(pointer:i32~a)->Session<@a>{return Session::<@a>{bytes:bytes_new(),pointer:pointer}}
fn advance<@a>(session:Session<@a>~){let p=session.pointer;p.*=p.*+1;bytes_push(session.bytes,65u8)}
fn relay<@a>(session:Session<@a>)->Session<@a>{return session}
fn main()->i32{var n=41;if true{var session=relay(make(n~));advance(session~)}return n}
