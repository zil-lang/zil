package Session<@a>{manages bytes:ByteBuffer;pointer:i32~a}
fn make<@a>(pointer:i32~a)->Session<@a>{
    return Session::<@a>{bytes:bytes_new(),pointer:pointer}
}
fn maybe_replace<@a>(session:Session<@a>~,next:i32~a,condition:bool){
    if condition {session.pointer=next}
}
fn main()->i32{
    var old=1
    var next=41
    var session=make(old~)
    maybe_replace(session~,next~,true)
    old=7
    let pointer=session.pointer
    pointer.*=pointer.*+1
    return 0
}
