pub fn seed<T>(value:T)->Vec<T>{
    let items:Vec<T>=Vec.new();
    if !items.reserve(3){return items;}
    items.push(value);
    return items;
}
pub fn push<T>(items:Vec<T>,value:T)->()!T{return items.push(value);}
pub fn pop<T>(items:Vec<T>)->T!(){return .err(items.pop());}
pub fn release<T>(value:T){}
pub fn erase<T>(items:Vec<T>,at:i64)->i32!(){
    let count=items.len();
    if at<0||at>=count{return 9;}
    let suffix:Vec<T>=Vec.new();
    if !suffix.reserve(count){return 1;}
    while items.len()>at+1{let value=items.pop()!;suffix.push(value);}
    release(items.pop()!);
    while suffix.len()>0{let value=suffix.pop()!;items.push(value);}
    return 0;
}
