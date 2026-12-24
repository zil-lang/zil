import model;

pub fn forward<T>(result:Vec<T>!model.Error)->Vec<T>!model.Error
 => result;

pub fn accept<T>(pending:Vec<T>!model.Error)->Vec<T>!model.Error
 {
    let moved=pending;
    return forward(moved);
}
