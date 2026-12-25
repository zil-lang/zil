import state;
struct Leaf{marker:state.Mark,bytes:Vec<u8>,sum:i32,}
struct Root{child:Leaf,id:i32,}
pub fn active(id:i32)->#Fn~(i32)->i32{
    var root=Root{child:Leaf{marker:state.Mark{code:96+id},bytes:Vec.new(),sum:id*10},id:id};
    return (event:i32)=>{
        var child=root.child;
        if !child.bytes.reserve(child.bytes.len()+1){root.child=child;return -1;}
        if !child.bytes.push(u8(event)){root.child=child;return -2;}
        child.sum+=event;
        let answer=child.sum;
        root.child=child;
        return answer;
    };
}
pub fn once(id:i32)->#Fn()->i32{
    let marker=state.Mark{code:48+id};
    let bytes=Vec.new();
    return move()=>{
        marker.code;
        let owned=bytes;
        if !owned.reserve(1){return -1;}
        if !owned.push(7u8){return -2;}
        return 0;
    };
}
