struct Marker { n:u64, }

fn make()->Vec<u64> {
    let values:Vec<u64>=Vec.new();
    values.reserve(1);
    values.push(11u64);
    return values;
}

fn reader()->#Fn()->u64 {
    let packet=(make(),Marker{n:3u64},[5u64,7u64]);
    return move()=>{
        let (values,marker,bytes)=packet;
        return values.at(0).*+marker.n+bytes[0];
    };
}

fn result()->u64 {
    let read=reader();
    return read();
}
