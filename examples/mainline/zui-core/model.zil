import portable;

pub struct Mark { pub code: i32, }
impl Drop for Mark { fn drop(self~) { portable.emit(self.code); } }

pub struct Node {
    marker: Mark,
    bytes: Vec<u8>,
    pub id: i32,
    pub ready: bool,
}
pub struct Subscription {
    marker: Mark,
    bytes: Vec<u8>,
    pub id: i32,
    pub start: i32,
    pub ready: bool,
}
pub fn node(id: i32) -> Node {
    let marker = Mark { code: 65 + id };
    let bytes = Vec.new();
    let ready = bytes.reserve(1);
    if ready { bytes.push(u8(id)); } else { portable.emit(70); }
    return Node { marker: marker, bytes: bytes, id: id, ready: ready };
}
pub fn subscription(id: i32, start: i32) -> Subscription {
    let marker = Mark { code: start + id };
    let bytes = Vec.new();
    let ready = bytes.reserve(1);
    if ready { bytes.push(u8(id)); } else { portable.emit(70); }
    return Subscription { marker: marker, bytes: bytes, id: id, start: start, ready: ready };
}
