struct Payload {bytes:Vec<u8>,pub count:i32,}
fn worker(cell:Mutex<Payload>^)->i32 {
    var guard=mutex_lock(cell);
    let value=mutex_value(guard~);
    value.count+=1;
    return 0;
}
fn main()->i32!MutexCreateError {
    let bytes:Vec<u8>=Vec.new();
    let cell=mutex_create(Payload{bytes:bytes,count:0})!;
    let t = go worker(cell^);
    let parent = worker(cell^);
    let child = t.wait();
    return mutex_with(cell^,(value:Payload~)->i32=>value.count-2)+child+parent;
}
