struct Cell { n:u64, tag:i32, }
fn make(ok:bool)->Vec<Cell>!Vec<u64> {
    if ok {
        let records:Vec<Cell>=Vec.new();
        records.reserve(1);
        records.push(Cell{n:18446744073709551610u64,tag:7});
        return records;
    }
    let numbers:Vec<u64>=Vec.new();
    numbers.reserve(1);
    numbers.push(18446744073709551613u64);
    return .err(numbers);
}
fn result()->u64 {
    var observed:u64=0u64;
    make(true) match {
        .ok(records)=>{
            let cell=records.at(0);
            if cell.tag!=7 { return 1u64; }
            observed=cell.n;
        },
        .err(_)=>{return 2u64;}
    };
    if observed!=18446744073709551610u64 { return 3u64; }
    make(false) match {
        .ok(_)=>{return 4u64;},
        .err(numbers)=>{return numbers.at(0).*;}
    };
}
