struct Payload {bytes:Vec<u8>,pub count:i32,}
fn escape(cell:Mutex<Payload>^)->Payload~ {
    var guard=mutex_lock(cell);
    return mutex_value(guard~);
}
fn main(){}
