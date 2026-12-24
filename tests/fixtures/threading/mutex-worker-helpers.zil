fn increment(cell:Mutex<i32>^)->(){
    var guard=mutex_lock(cell);
    let value=mutex_value(guard~);
    value.*+=1;
}
fn positive(cell:Mutex<i32>^)->bool{
    var guard=mutex_lock(cell);
    let value=mutex_value(guard~);
    return value.*>0;
}
fn twice(value:i64)->i64{return value+value;}
fn checked(value:i32)->(i32,bool){return (value,true);}
fn worker(cell:Mutex<i32>^)->i32{
    increment(cell);
    let (value,valid)=checked(3);
    if positive(cell) && twice(i64(value))==6 && valid{return 0;}
    return 1;
}
fn run(cell:Mutex<i32>^)->i32{
    let t = go worker(cell);
    let parent = worker(cell);
    let child = t.wait();
    var guard=mutex_lock(cell);
    let value=mutex_value(guard~);
    let count=value.*;
    mutex_unlock(guard);
    if count==2 && child==0 && parent==0{return 0;}
    return 92;
}
fn entry()->i32!MutexCreateError{
    let cell=mutex_create(0)!;
    return run(cell^);
}
fn main()->i32{
    entry() match {.ok(value)=>{return value;},.err(_)=>{return 91;}};
}
