enum Choice { First(Vec<u64>), Second(Vec<u64>), }
struct Carrier { choice:Choice, stamp:i32, }
fn make(n:u64)->Vec<u64> {
    let values:Vec<u64>=Vec.new();
    values.reserve(1);
    values.push(n);
    return values;
}
fn result()->u64 {
    var carrier=Carrier{choice:Choice.First(make(18446744073709551610u64)),stamp:7};
    carrier.choice=Choice.Second(make(18446744073709551612u64));
    let stamp=carrier.stamp;
    let choice=carrier.choice;
    if stamp!=7 { return 1u64; }
    choice match {
        Choice.First(values)=>{return values.at(0).*;},
        Choice.Second(values)=>{return values.at(0).*;}
    };
}
