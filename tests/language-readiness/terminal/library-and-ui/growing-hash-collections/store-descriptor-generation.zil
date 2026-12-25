struct Holder { items:Vec<i64>, }
fn main()->i32 {
    let items:Vec<i64>=Vec.new();
    if !items.reserve(1) {return 1;}
    items.push(11);
    var holder=Holder{items:items};
    var pointer=holder~;
    let old=pointer.items;
    let child=old.at(0);
    let value=child.*;
    pointer=holder~;
    if pointer.items.len()!=1 {return 2;}
    return i32(value)-11;
}
