struct Cell { n:u64 }
struct Holder { data:Vec<Cell> }
enum Choice { First(Holder), Second(Holder) }
enum Fault { Bad }
fn make(n:u64)->Holder {
    let items:Vec<Cell>=Vec.new()
    items.reserve(1)
    items.push(Cell{n:n})
    return Holder{data:items}
}
fn relay(value:(Holder,i32))->(Holder,i32) { return value }
fn fallible(value:Holder,fail:bool)->Holder!Fault {
    if fail { return Fault.Bad() }
    return value
}
fn result()->u64 {
    let (first,mark)=relay((make(18446744073709551612u64),7))
    if mark!=7 { return 1u64 }
    var sum=Choice.First(first)
    sum=Choice.Second(make(18446744073709551613u64))
    match sum {
        Choice.First(item)=>{return item.data.at(0).n},
        Choice.Second(item)=>{
            match fallible(item,false) {
                .ok(ready)=>{return ready.data.at(0).n},
                .err(_)=>{return 2u64}
            }
        }
    }
}
