enum Choice { Value(Vec<u64>) }
fn make(n:u64)->Vec<u64> {
    let values:Vec<u64>=Vec.new()
    values.reserve(1)
    values.push(n)
    return values
}
fn fail()->u64!i32 { let code:i32=7; return code }
fn mutable()->impl FnMut()->u64!i32 {
    var choice=Choice.Value(make(11u64))
    return move()=>{
        let previous=choice
        choice=Choice.Value(make(12u64))
        if make(1u64).len()==1 { return fail() }
        match previous { Choice.Value(values)=>{return values.at(0).*} }
    }
}
fn result()->u64 {
    var f=mutable()
    match f() {
        .ok(n)=>{return n},
        .err(_)=>{return 17u64}
    }
}
