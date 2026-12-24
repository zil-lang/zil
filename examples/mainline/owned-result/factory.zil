import model;

pub fn marker(mode:i32)->model.Mark!model.Error {
    if mode==5 { return .err(model.Error.Failed); };
    return model.marker(77);
}

pub fn buffer(mode:i32)->Vec<u8>!model.Error {
    let marker=model.marker(66);
    let buffer=Vec.new();
    if !buffer.reserve(1) { return .err(model.Error.Failed); };
    buffer.push(u8(65));
    if !buffer.reserve(4) { return .err(model.Error.Failed); };
    if mode==1 { return .err(model.Error.Failed); };
    return buffer;
}

pub fn store(mode:i32)->Vec<model.Item>!model.Error {
    let marker=model.marker(83);
    let store:Vec<model.Item> = Vec.new();
    if !store.reserve(1) { return .err(model.Error.Failed); };
    store.push(model.item(67));
    if !store.reserve(3) { return .err(model.Error.Failed); };
    if mode==2 { return .err(model.Error.Failed); };
    return store;
}
