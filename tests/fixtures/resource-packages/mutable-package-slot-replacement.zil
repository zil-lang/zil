package Session<@a>{manages bytes:ByteBuffer;pointer:i32~a}
fn make<@a>(pointer:i32~a)->Session<@a>{
    return Session::<@a>{bytes:bytes_new(),pointer:pointer}
}
fn replace<@a>(session:Session<@a>~,next:i32~a){
    session.pointer=next
}
fn observe<@a>(session:Session<@a>~){}
fn relay<@a>(session:Session<@a>~,next:i32~a){
    replace(session,next)
    observe(session)
}
fn main()->i32{
    var old=1
    var next=41
    if true {
        var session=make(old~)
        relay(session~,next~)
        old=7
        let pointer=session.pointer
        pointer.*=pointer.*+1
    }
    if old==7 && next==42 {return 0}
    return 1
}
