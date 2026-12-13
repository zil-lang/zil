pub package Session<@a>{manages bytes:ByteBuffer;pointer:i32~a}
pub fn make<@a>(pointer:i32~a)->Session<@a>{return Session::<@a>{bytes:bytes_new(),pointer:pointer}}
pub fn replace<@a>(session:Session<@a>~,next:i32~a){session.pointer=next}
pub fn read<@a>(session:Session<@a>~)->i32{let pointer=session.pointer;return pointer.*}
