extern "C" fn putchar(value:i32)->i32;

pub struct Marker { pub code:i32, }
impl Drop for Marker { fn drop(self~) { unsafe { putchar(self.code); } } }

pub struct Leaf { data:Vec<u8>, marker:Marker, }
pub struct Pair { left:Leaf, right:Leaf, tag:i32, }
pub struct Root { child:Pair, pub tail:i32, }

fn leaf(code:i32,size:i64)->Leaf!() {
    let marker=Marker{code:code};
    let data=Vec.new();
    if !data.reserve(size) { return .err(()); }
    return Leaf{data:data,marker:marker};
}

pub fn make(code:i32,size:i64)->Root!() {
    let left=leaf(code,size)!;
    let right=leaf(code+1,size+1)!;
    return Root{child:Pair{left:left,right:right,tag:code},tail:code+2};
}
