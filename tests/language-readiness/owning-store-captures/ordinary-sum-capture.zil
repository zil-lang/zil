enum Choice { Value(Vec<u64>), }
struct Carrier { choice:Choice, }
fn make()->Vec<u64> {
    let values:Vec<u64>=Vec.new();
    values.reserve(1);
    values.push(18446744073709551614u64);
    return values;
}
fn relay(value:Carrier)->Carrier { return value; }
fn produce()->#Fn()->u64 {
    let carrier=Carrier{choice:Choice.Value(make())};
    return move()=>{
        let owned=relay(carrier);
        let choice=owned.choice;
        choice match { Choice.Value(values)=>{return values.at(0).*;} }
    };
}
fn result()->u64 { let f=produce();return f(); }
