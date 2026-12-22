import model;
pub fn run<F:Fn~(model.Item^)->model.Reply!void>(handler:F~,item:model.Item^)->model.Reply!void{
    return handler(item)
}
