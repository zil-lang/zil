enum Fault{NoMemory,}
fn fail()->i32!Fault{return .err(Fault.NoMemory);}
fn run<F:Fn^()->i32>(f:F)->i32!Fault{
    if f()!=0{let error:Fault=Fault.NoMemory;return .err(error);}
    return 7;
}
fn main()->i32{let f=()->i32=>1;_ = run(f);return 0;}
