import model;
pub fn run<F:FnMut(model.Item^)->model.Reply!void>(handler:F~,item:model.Item^)->model.Reply!void{
    return handler(item)
}
