struct Carrier { data:(Vec<u64>,i32), stamp:i32, }
fn make()->Vec<u64> {
    let values:Vec<u64>=Vec.new();
    values.reserve(1);
    values.push(18446744073709551611u64);
    return values;
}
fn relay(value:Carrier)->Carrier { return value; }
fn result()->u64 {
    let carrier=relay(Carrier{data:(make(),7),stamp:9});
    let stamp=carrier.stamp;
    let data=carrier.data;
    let (values,tag)=data;
    if stamp!=9 || tag!=7 { return 1u64; }
    return values.at(0).*;
}
