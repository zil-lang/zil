import model;
import dispatch;
fn main()->i32!void{
    let item=model.item()!;
    var count=0;
    var handler=move(item:model.Item^)->model.Reply!void=>{
        count+=1;return model.reply(item,count)
    };
    let first=dispatch.run(handler~,item^)!;
    let second=dispatch.run(handler~,item^)!;
    if first.tag!=8||second.tag!=9||item.tag!=7{return 2}
    model.emit(88);return 0
}
