struct Carrier { outcome:i32!Vec<u64>, stamp:i32, }
fn fail()->i32!Vec<u64> {
    let values:Vec<u64>=Vec.new();
    values.reserve(1);
    values.push(18446744073709551613u64);
    return .err(values);
}
fn result()->u64 {
    let carrier=Carrier{outcome:fail(),stamp:7};
    let stamp=carrier.stamp;
    let outcome=carrier.outcome;
    if stamp!=7 { return 1u64; }
    outcome match {
        .ok(_)=>{return 2u64;},
        .err(values)=>{return values.at(0).*;}
    };
}
