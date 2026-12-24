enum Choice { Value(Vec<u64>), }
fn make(n:u64)->Vec<u64> {
    let values:Vec<u64>=Vec.new();
    values.reserve(1);
    values.push(n);
    return values;
}
fn dual_mutator()->#Fn~()->u64 {
    var left=Choice.Value(make(11u64));
    var right=Choice.Value(make(13u64));
    return move()=>{
        let old_left=left;
        left=Choice.Value(make(17u64));
        let old_right=right;
        right=Choice.Value(make(19u64));
        old_left match { Choice.Value(values)=>{return values.at(0).*;} }
    };
}
fn result()->u64 {
    var f=dual_mutator();
    return f()+f();
}
