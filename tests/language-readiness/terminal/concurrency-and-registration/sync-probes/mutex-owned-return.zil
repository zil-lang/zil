struct Payload {bytes:Vec<u8>,pub count:i32,}
fn make(value:Payload)->Mutex<Payload>!MutexCreateError {
    return mutex_create(value);
}
fn main()->i32!MutexCreateError {
    let bytes:Vec<u8>=Vec.new();
    let cell=make(Payload{bytes:bytes,count:7})!;
    var guard=mutex_lock(cell^);
    let value=mutex_value(guard~);
    value.count+=1;
    let answer=value.count;
    mutex_unlock(guard);
    return answer-8;
}
