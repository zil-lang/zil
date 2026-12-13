package Payload {manages bytes:ByteBuffer;pub count:i32}
fn make(value:Payload)->Mutex<Payload>!MutexCreateError contract{result(create)} {
    return mutex_create(value)
}
fn main()->i32!MutexCreateError {
    let bytes=bytes_new()
    let cell=make(Payload{bytes:give bytes,count:7})!
    var guard=mutex_lock(cell)
    let value=mutex_value(guard~)
    value.count+=1
    let answer=value.count
    mutex_unlock(guard)
    return answer-8
}
