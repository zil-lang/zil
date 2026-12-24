struct ReadHold<@a> { at:i32^a, }
fn hold<@a>(at:i32^a)->ReadHold<@a> { return ReadHold::<@a>{at:at}; }
struct Reply { data:Vec<u8>, tag:i64, }
fn main()->i32 {
    let number=7;
    let held=hold(number^);
    let data=Vec.new();
    if !data.reserve(1) {return 1;}
    if !data.push(66u8) {return 2;}
    var reply=Reply{data:data,tag:20};
    let view=reply.data.as_slice();
    let observed=view[0];
    reply.data.reserve(2);
    return i32(observed)-66+held.at.*-7;
}
