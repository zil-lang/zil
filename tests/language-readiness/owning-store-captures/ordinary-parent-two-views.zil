struct Pair { first:Vec<u64>, second:Vec<u64>, }
fn result()->u64 {
    let a:Vec<u64>=Vec.new();
    let b:Vec<u64>=Vec.new();
    a.reserve(1);
    b.reserve(1);
    a.push(18446744073709551610u64);
    b.push(2u64);
    let parent=Pair{first:a,second:b};
    let first=parent.first.at_mut(0);
    let second=parent.second.at_mut(0);
    second.*=3u64;
    return first.*+second.*;
}
