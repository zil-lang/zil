import model;
fn ordinary(call:bool)->i32!model.Fault{
    model.emit(83);
    defer{model.emit(81);}
    let mark=model.Mark{code:77};
    let buffer=Vec.new();
    if !buffer.reserve(1){return model.Fault.NoMemory;}
    buffer.push(86u8);
    var count=0;
    var handler=move(event:model.Event)->model.Reply=>{
        let view=buffer.as_slice();
        let extra=i32(view[0])-86+mark.code-77;
        count+=1;
        model.emit(48+count);
        return model.reply(event,count+extra);
    };
    if !call{return 0;}
    let first=handler(model.prepare(65,41,false)!);
    let a=model.render(first,42);
    let second=handler(model.prepare(66,40,false)!);
    return a+model.render(second,42);
}
fn main()->i32!model.Fault{
    let mode=model.read()-48;
    if mode==0{return ordinary(true);}
    if mode==1{return ordinary(false);}
    return 9;
}
