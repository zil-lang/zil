extern "C" fn putchar(c:i32)->i32;
fn emit(c:i32){unsafe{putchar(c);}}
struct R{n:i32,}
impl Drop for R{fn drop(self~) {emit(self.n);}}
struct Leaf{buffer:Vec<u8>,marker:R,value:i32,}
struct Root{child:Leaf,tag:i32,}
fn value(p:Root^)->i32{return p.child.value+p.child.marker.n+p.tag;}
fn main()->i32{
    let bytes=Vec.new();
    if !bytes.reserve(16){emit(70);return 10;}
    let root=Root{child:Leaf{buffer:bytes,marker:R{n:65},value:7},tag:11};
    let p=root^;
    let n=value(p);
    let extra=Vec.new();
    if !extra.reserve(32){emit(71);return 11;}
    emit(88);
    return n-83;
}
