package Session<@a>{manages bytes:ByteBuffer;pointer:i32~a}
fn make<@a>(pointer:i32~a)->Session<@a>{return Session::<@a>{bytes:bytes_new(),pointer:pointer}}
fn main()->i32{
    var n=41
    if true {
        var session=make(n~)
        let pointer=session.pointer
        pointer.*=pointer.*+1
    }
    if n==42 {return 0}
    return 1
}
