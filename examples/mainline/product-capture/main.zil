extern "C" fn putchar(code:i32)->i32;
fn emit(code:i32){unsafe{putchar(code);}}
struct Marker{code:i32,}
impl Drop for Marker{fn drop(self~) {emit(self.code);}}
struct Leaf{first:Marker,second:Marker,n:i32,}
struct Node{lead:Marker,child:Leaf,tail:Marker,tag:i32,}
struct Root{child:Node,tag:i32,}
struct State<F>{bytes:Vec<u8>,callback:F,}

fn root(base:i32)->Root{
    return Root{child:Node{lead:Marker{code:base},
        child:Leaf{first:Marker{code:base+1},second:Marker{code:base+2},n:base},
        tail:Marker{code:base+3},tag:base},tag:base};
}
fn make(input:Root)->#Fn^()->i32{
    return move()=>input.tag;
}
fn pack<F:Fn^()->i32>(callback:F)->State<F>{
    return State::<F>{bytes:Vec.new(),callback:callback};
}
fn seed<T>(first:T,second:T)->Vec<T>{
    let items:Vec<T>=Vec.new();
    if !items.reserve(2){return items;}
    items.push(first);
    items.push(second);
    return items;
}
fn main()->i32{
    let items=seed(pack(make(root(65))),pack(make(root(69))));
    if items.len()!=2{return 1;}
    if items.at(0).callback()!=65 || items.at(1).callback()!=69{return 8;}
    if !items.reserve(4){return 2;}
    if items.at(1).callback()!=69 || items.at(0).callback()!=65{return 8;}
    return 0;
}
