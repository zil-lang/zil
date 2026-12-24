enum Choice { Value(Vec<u64>), }
fn make(n:u64)->Vec<u64> {
    let values:Vec<u64>=Vec.new();
    values.reserve(1);
    values.push(n);
    return values;
}
fn make_error()->i32!Vec<u64> { return .err(make(18446744073709551614u64)); }
fn relay_error(value:i32!Vec<u64>)->i32!Vec<u64> { return value; }

fn tuple_reader()->#Fn^()->u64 {
    let pair=(make(18446744073709551610u64),7);
    return move()=>{
        let (values^,tag)=pair;
        if tag!=7 { return 1u64; }
        return values.at(0).*;
    };
}
fn enum_mutator()->#Fn~()->u64 {
    var choice=Choice.Value(make(18446744073709551611u64));
    return move()=>{
        let previous=choice;
        choice=Choice.Value(make(18446744073709551612u64));
        previous match { Choice.Value(values)=>{return values.at(0).*;} }
    };
}
fn error_consumer()->#Fn()->u64 {
    let outcome=make_error();
    return move()=>{
        let previous=relay_error(outcome);
        previous match {
            .ok(_)=>{return 2u64;},
            .err(values)=>{return values.at(0).*;}
        }
    };
}
fn result()->u64 {
    let reader=tuple_reader();
    var mutator=enum_mutator();
    let consumer=error_consumer();
    if reader()!=18446744073709551610u64 { return 3u64; }
    if mutator()!=18446744073709551611u64 { return 4u64; }
    if mutator()!=18446744073709551612u64 { return 5u64; }
    return consumer();
}
