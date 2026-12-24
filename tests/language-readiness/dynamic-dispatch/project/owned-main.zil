import a;
import b;
fn select(which:bool)->Box<dyn a.Read>!DynCreateError{
    if which{return a.first();}
    return b.second();
}
fn read_one(which:bool)->i32!DynCreateError{
    let owned=select(which)!;
    return a.read_owned(owned);
}
fn main()->i32{
    let left=read_one(true);
    let right=read_one(false);
    var total:i32=0;
    left match {.ok(v)=>{total+=v;},.err(_)=>{return 100;}};
    right match {.ok(v)=>{total+=v;},.err(_)=>{return 100;}};
    return total;
}
