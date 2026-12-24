struct Session<@a>{bytes:Vec<u8>,pointer:i32~a,}
fn make<@a>(pointer:i32~a)->Session<@a>{return Session::<@a>{bytes:Vec.new(),pointer:pointer};}
fn advance<@a>(session:Session<@a>~){let p=session.pointer;p.*=p.*+1;session.bytes.push(65u8);}
fn relay<@a>(session:Session<@a>)->Session<@a>{return session;}
fn main()->i32{var n=41;if true{var session=relay(make(n~));advance(session~);}return n;}
