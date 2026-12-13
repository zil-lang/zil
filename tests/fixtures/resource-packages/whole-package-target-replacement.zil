package Session<@a>{manages bytes:ByteBuffer;pointer:i32~a}
fn make<@a>(pointer:i32~a)->Session<@a>{return Session::<@a>{bytes:bytes_new(),pointer:pointer}}
fn replace<@a>(old:Session<@a>,next:i32~a)->Session<@a>{
    return Session::<@a>{bytes:bytes_new(),pointer:next}
}
fn main()->i32{
    var first=10
    var second=41
    if true {
        var session=make(first~)
        session=replace(session,second~)
        let pointer=session.pointer
        pointer.*=pointer.*+1
    }
    if first==10 && second==42 {return 0}
    return 1
}
