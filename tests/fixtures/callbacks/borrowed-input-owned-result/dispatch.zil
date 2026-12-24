import model;
pub fn run<F:Fn~(model.Item^)->model.Reply!()>(handler:F~,item:model.Item^)->model.Reply!(){
    return handler(item);
}
