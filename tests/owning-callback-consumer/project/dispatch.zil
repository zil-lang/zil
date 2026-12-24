import model;
pub fn dispatch<F:Fn(model.Event)->model.Reply>(handler:F,event:model.Event)->model.Reply{
    return handler(event);
}
pub fn packet<F:Fn(model.Packet)->model.Packet>(handler:F,event:model.Packet)->model.Packet{
    return handler(event);
}
pub fn fallible<F:Fn(model.Packet!model.Fault)->model.Packet!model.Fault>(handler:F,event:model.Packet!model.Fault)->model.Packet!model.Fault{
    return handler(event);
}
pub fn items<F:Fn(model.Items)->model.Items>(handler:F,event:model.Items)->model.Items{
    return handler(event);
}
pub fn owned_error<F:Fn(model.Event)->model.Reply!model.OwnedFault>(handler:F,event:model.Event)->model.Reply!model.OwnedFault{
    return handler(event);
}
