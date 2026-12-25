fn fail()->i32!Vec<u64> {
    let values:Vec<u64>=Vec.new();
    values.reserve(1);
    values.push(18446744073709551610u64);
    return .err(values);
}
fn result()->u64 {
    fail() match {
        .ok(_)=>{return 1u64;},
        .err(values)=>{return values.at(0).*;}
    };
}
