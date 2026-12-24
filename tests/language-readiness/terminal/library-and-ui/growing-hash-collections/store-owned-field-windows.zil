struct Pair { left:Vec<i64>, right:Vec<i64>, }
fn inspect(pair:Pair~)->i64 {
    let left=pair.left.at(0);
    let value=left.*;
    return value+pair.left.len()-1;
}
fn main()->i32 {
    let left:Vec<i64>=Vec.new();
    let right:Vec<i64>=Vec.new();
    if !left.reserve(1) || !right.reserve(1) {return 1;}
    left.push(11);
    right.push(12);
    var pair=Pair{left:left,right:right};
    let previous=pair.left.at(0);
    let next=pair.right.at_mut(0);
    next.*=22;
    let value=previous.*;
    if inspect(pair~)!=11 {return 2;}
    return i32(value)-11;
}
