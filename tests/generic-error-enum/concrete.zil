enum Fault{NoMemory}
fn fail()->i32!Fault{return Fault.NoMemory}
fn run()->i32!Fault{
    let f=()->i32=>1
    if f()!=0{return Fault.NoMemory}
    return 7
}
fn main()->i32{run();return 0}
