import model;
pub fn set(count:i32,base:i32)->model.Items!model.Fault{
    var values:Vec<model.Leaf>=Vec.new();
    if !values.reserve(i64(count)){
        return .err(model.failure(model.items(values)));
    }
    for i in 0..count{
        let mark=model.Mark{code:base+i};
        var bytes:Vec<u8>=Vec.new();
        if !bytes.reserve(1){
            return .err(model.failure(model.items(values)));
        }
        bytes.push(7u8);
        values.push(model.leaf(mark,bytes));
    }
    return model.items(values);
}
pub fn session(count:i32,fail:bool,left:i32,right:i32)->model.Session!model.Fault{
    let subscriptions=set(count,left)!;
    if fail{return .err(model.failure(subscriptions));}
    let nodes=set(count,right)!;
    return model.complete(subscriptions,nodes);
}
