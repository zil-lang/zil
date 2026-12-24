import model;

pub fn build<T>(a:T,b:T,fail:bool)->Vec<T>!model.Error
 {
    let store:Vec<T>=Vec.new();
    if !store.reserve(1) { return .err(model.Error.Allocate); };
    store.push(a);
    if !store.reserve(4) { return .err(model.Error.Allocate); };
    store.push(b);
    if fail { return .err(model.Error.Logical); };
    return store;
}

pub fn checked<T>(a:T,b:T,fail:bool)->Vec<T>!model.Error
 {
    let pending=build(a,b,fail);
    let moved=pending;
    let store=moved!;
    return store;
}
