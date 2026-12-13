import model;

pub fn forward<T:StoreElement>(give result:Store<T>!model.Error)->Store<T>!model.Error
contract { result(give) } => result

pub fn accept<T:StoreElement>(give pending:Store<T>!model.Error)->Store<T>!model.Error
contract { result(give) } {
    let moved=pending;
    return forward(moved)
}
