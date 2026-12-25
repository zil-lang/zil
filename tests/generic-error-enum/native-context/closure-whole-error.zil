enum Fault { Bad, }
fn main()->i32!Fault {
    let value:i32!Fault=.err(Fault.Bad);
    let f=(arg:i32!Fault)->i32!Fault=>arg;
    return f(value);
}
